import Foundation
import CoreGraphics
import Carbon

/// Private tag carried in `eventSourceUserData` by every event deskd posts.
/// Anything without it is the user (hardware, remote desktop, other tools).
let deskdEventTag: Int64 = 0x0DE5_4D0C_7A6E_1E55

/// Shared safety state: user idle tracking, the stop latch, guard window.
/// All mutable fields are guarded by `cond`; waiters are woken on user input
/// and on stop so an action in flight can stop between parts at once.
final class Safety {
    static let shared = Safety()

    let cond = NSCondition()
    // Guarded by cond.
    private var lastUserInputMono: Double = -1e12
    private(set) var lastUserInputWall: Double = 0
    private var userSeq: UInt64 = 0
    private var forgiveUntilMono: Double = 0
    private var stopSeq: UInt64 = 0
    private var _stopped = false
    private var _stopSource: String?
    private var _guardMs: Double = 700
    private var _tapAlive = false
    private var lastEmitMono: [String: Double] = [:]
    private var emitWindow: [Double] = []
    private var escTimes: [Double] = []

    private var _reviewKeyGate: ((ReviewKeyInput) -> ReviewKeyOutcome)?
    private var _reviewTapActive = false

    /// Set by the review card while it is open. Every Return / Enter /
    /// Escape the taps see goes through it (ReviewKeyTracker in Policy.swift
    /// decides); it resolves the card itself when the key answers it.
    var reviewKeyGate: ((ReviewKeyInput) -> ReviewKeyOutcome)? {
        get { cond.lock(); defer { cond.unlock() }; return _reviewKeyGate }
        set { cond.lock(); _reviewKeyGate = newValue; cond.unlock() }
    }

    /// True while the active (swallowing) review key tap is installed.
    var reviewTapActive: Bool {
        get { cond.lock(); defer { cond.unlock() }; return _reviewTapActive }
        set { cond.lock(); _reviewTapActive = newValue; cond.unlock() }
    }

    let stopHotkeyDescription = "ctrl+option+cmd+."

    init() {
        // Seed idle from the HID system so a user typing at startup counts.
        let types: [CGEventType] = [.mouseMoved, .leftMouseDown, .keyDown, .scrollWheel, .rightMouseDown, .leftMouseDragged]
        var minSecs = Double.greatestFiniteMagnitude
        for t in types {
            let s = CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: t)
            if s.isFinite && s >= 0 { minSecs = min(minSecs, s) }
        }
        if minSecs < 1e9 {
            lastUserInputMono = monoMs() - minSecs * 1000
            lastUserInputWall = wallNow() - minSecs
        }
    }

    // MARK: reads

    var guardMs: Double {
        cond.lock(); defer { cond.unlock() }
        return _guardMs
    }

    func setGuardMs(_ v: Double) {
        cond.lock()
        _guardMs = min(5000, max(250, v))
        cond.unlock()
    }

    var idleMs: Double {
        cond.lock(); defer { cond.unlock() }
        return max(0, monoMs() - lastUserInputMono)
    }

    var stopped: Bool {
        cond.lock(); defer { cond.unlock() }
        return _stopped
    }

    var stopSource: String? {
        cond.lock(); defer { cond.unlock() }
        return _stopSource
    }

    var tapAlive: Bool {
        get { cond.lock(); defer { cond.unlock() }; return _tapAlive }
        set { cond.lock(); _tapAlive = newValue; cond.unlock() }
    }

    struct Snapshot {
        let userSeq: UInt64
        let stopSeq: UInt64
        let idleMs: Double
        let stopped: Bool
        let guardMs: Double
        let tapAlive: Bool
        let lastUserWall: Double
    }

    func snapshot() -> Snapshot {
        cond.lock(); defer { cond.unlock() }
        return Snapshot(userSeq: userSeq, stopSeq: stopSeq, idleMs: max(0, monoMs() - lastUserInputMono),
                        stopped: _stopped, guardMs: _guardMs, tapAlive: _tapAlive, lastUserWall: lastUserInputWall)
    }

    // MARK: writes

    func lastUserInputMonoValue() -> Double {
        cond.lock(); defer { cond.unlock() }
        return lastUserInputMono
    }

    /// The user answered a review card with a click or Return/Escape. The
    /// input they made while the card was open (moving to the button, the
    /// press itself) was the answer, not a takeover, so it must not make the
    /// approved action fail with user_active. Input before the card opened
    /// still counts, and input more than 350 ms after the answer counts again.
    func forgiveReviewAnswer(lastInputAtOpen: Double) {
        cond.lock()
        lastUserInputMono = min(lastUserInputMono, lastInputAtOpen)
        forgiveUntilMono = monoMs() + 350
        cond.unlock()
    }

    /// Real (untagged) input seen by the tap.
    func noteUserInput(kind: String) {
        let now = monoMs()
        cond.lock()
        if now < forgiveUntilMono {
            // The tail of a gesture that answered a review card (mouse-up,
            // key-up): not a sign the user wants control back.
            cond.unlock()
            return
        }
        let idleBefore = now - lastUserInputMono
        lastUserInputMono = now
        lastUserInputWall = wallNow()
        userSeq &+= 1
        // Rate limit user_input events: at most 5 per second overall.
        emitWindow = emitWindow.filter { now - $0 < 1000 }
        // Pointer moves take at most 3 of the 5, so a click or a key in the
        // same second is still reported as what it is.
        let shouldEmit = emitWindow.count < (kind == "move" ? 3 : 5)
        if shouldEmit { emitWindow.append(now) }
        cond.broadcast()
        cond.unlock()
        if shouldEmit {
            let f: JSON = ["kind": kind, "idle_before_ms": Int(max(0, idleBefore))]
            // Never write to clients on the tap thread.
            eventQueue.async { Hub.shared.emit("user_input", f) }
        }
    }

    /// Set the stop latch. Idempotent; the first source wins.
    func latchStop(source: String, reason: String? = nil) {
        cond.lock()
        let already = _stopped
        if !already {
            _stopped = true
            _stopSource = source
        }
        stopSeq &+= 1
        cond.broadcast()
        cond.unlock()
        if already { return }
        dlog("stop latched by \(source)")
        Speaker.shared.stopNow()
        Overlay.onStopLatched()
        var f: JSON = ["source": source]
        if let r = reason { f["reason"] = r }
        let ts = wallNow()
        eventQueue.async {
            f["ts"] = ts
            Hub.shared.emitRaw("stopped", f)
        }
    }

    func resume() {
        cond.lock()
        let was = _stopped
        _stopped = false
        _stopSource = nil
        escTimes.removeAll()
        cond.unlock()
        if was {
            Overlay.onResumed()
            eventQueue.async { Hub.shared.emit("resumed", [:]) }
        }
    }

    /// Escape pressed by the user; three within 600 ms latches stop.
    func noteEscape() {
        let now = monoMs()
        cond.lock()
        escTimes = escTimes.filter { now - $0 <= 600 }
        escTimes.append(now)
        let fire = escTimes.count >= 3
        if fire { escTimes.removeAll() }
        cond.unlock()
        if fire { latchStop(source: "esc") }
    }

    /// Sleep up to `ms`, waking early on user input or stop after the given
    /// sequence numbers. Returns true if woken by an interruption.
    func interruptibleWait(ms: Double, userSeqAtStart: UInt64, stopSeqAtStart: UInt64) -> Bool {
        let deadline = Date(timeIntervalSinceNow: max(0, ms) / 1000)
        cond.lock()
        defer { cond.unlock() }
        while true {
            if userSeq != userSeqAtStart || stopSeq != stopSeqAtStart || _stopped { return true }
            if !cond.wait(until: deadline) {
                return userSeq != userSeqAtStart || stopSeq != stopSeqAtStart || _stopped
            }
        }
    }
}

/// Serial queue for events raised on the tap thread, so a slow client can
/// never stall the tap.
let eventQueue = DispatchQueue(label: "deskd.events", qos: .userInteractive)

/// Benchmark trace of foreign input (`trace.start` / `trace.stop`).
/// Reports only the kind of event, position and its source process; never
/// key codes, characters or modifier state.
final class Tracer {
    static let shared = Tracer()
    private let lock = NSLock()
    private var on = false
    private var moves = false
    private var lastMoveMono: Double = 0
    private var dropped = 0
    private var emitted = 0

    func start(_ p: Params) throws -> JSON {
        let m = try p.bool("moves") ?? false
        lock.lock()
        on = true
        moves = m
        emitted = 0
        dropped = 0
        lock.unlock()
        return ["tracing": true, "moves": m]
    }

    func stop() -> JSON {
        lock.lock()
        let r: JSON = ["tracing": false, "emitted": emitted, "moves_coalesced": dropped]
        on = false
        lock.unlock()
        return r
    }

    private static let timebase: (Double, Double) = {
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        return (Double(tb.numer), Double(max(1, tb.denom)))
    }()

    /// The event's own timestamp as unix seconds. CGEventTimestamp is
    /// documented as nanoseconds since boot but is mach ticks on some
    /// systems; accept whichever lands within the last 5 s, else use now.
    static func wallTs(_ e: CGEvent) -> (Double, Bool) {
        let w = wallNow()
        let raw = Double(e.timestamp)
        guard raw > 0 else { return (w, false) }
        let nowNs = Double(DispatchTime.now().uptimeNanoseconds)
        for ns in [raw, raw * timebase.0 / timebase.1] {
            let age = nowNs - ns
            if age >= -1e6 && age < 5e9 { return (w - max(0, age) / 1e9, true) }
        }
        return (w, false)
    }

    /// Called on the tap thread for untagged events only.
    func observe(type: CGEventType, event: CGEvent) {
        let kind: String
        switch type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown: kind = "mouse_down"
        case .leftMouseUp, .rightMouseUp, .otherMouseUp: kind = "mouse_up"
        case .keyDown: kind = "key_down"
        case .scrollWheel: kind = "scroll"
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged: kind = "mouse_move"
        default: return   // keyUp, flagsChanged: not reported
        }
        if type == .keyDown && event.getIntegerValueField(.keyboardEventAutorepeat) != 0 { return }
        lock.lock()
        guard on else { lock.unlock(); return }
        if kind == "mouse_move" {
            let now = monoMs()
            if !moves || now - lastMoveMono < 50 {
                if moves { dropped += 1 }
                lock.unlock()
                return
            }
            lastMoveMono = now
        }
        emitted += 1
        lock.unlock()
        let pid = event.getIntegerValueField(.eventSourceUnixProcessID)
        let stateId = event.getIntegerValueField(.eventSourceStateID)
        // Hardware events carry source pid 0 and the HID system state id (1).
        let synthetic = pid != 0 || stateId != Int64(CGEventSourceStateID.hidSystemState.rawValue)
        var f: JSON = ["kind": kind, "synthetic": synthetic, "source_pid": Int(pid), "source_state": Int(stateId)]
        if kind != "key_down" {
            let loc = event.location
            f["x"] = round1(loc.x)
            f["y"] = round1(loc.y)
        }
        let (ts, fromEvent) = Tracer.wallTs(event)
        f["ts_from"] = fromEvent ? "event" : "tap"
        eventQueue.async {
            f["ts"] = ts
            Hub.shared.emitRaw("input", f)
        }
    }
}

func secureInputEnabled() -> Bool {
    IsSecureEventInputEnabled()
}

// MARK: - Event taps

/// Owns the listen-only user-input tap (always on) and the active review key
/// tap (installed only while a review card is open), on a dedicated thread.
final class TapThread: Thread {
    static let shared = TapThread()
    fileprivate var listenTap: CFMachPort?
    fileprivate var reviewTap: CFMachPort?
    private var reviewSource: CFRunLoopSource?
    private(set) var runLoop: CFRunLoop?
    private let ready = DispatchSemaphore(value: 0)
    private(set) var startError: String?

    func startAndWait() {
        name = "deskd.tap"
        qualityOfService = .userInteractive
        start()
        _ = ready.wait(timeout: .now() + 3)
    }

    override func main() {
        runLoop = CFRunLoopGetCurrent()
        let types: [CGEventType] = [
            .mouseMoved, .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp,
            .otherMouseDown, .otherMouseUp, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged,
            .scrollWheel, .keyDown, .keyUp, .flagsChanged,
        ]
        var mask: CGEventMask = 0
        for t in types { mask |= (CGEventMask(1) << CGEventMask(t.rawValue)) }
        let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .tailAppendEventTap, options: .listenOnly,
                                    eventsOfInterest: mask, callback: listenCallback, userInfo: nil)
        guard let tap = tap else {
            startError = "could not create the listen-only event tap (Input Monitoring not granted?)"
            dlog(startError ?? "")
            ready.signal()
            return
        }
        listenTap = tap
        let src = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0)
        CFRunLoopAddSource(CFRunLoopGetCurrent(), src, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        Safety.shared.tapAlive = CGEvent.tapIsEnabled(tap: tap)
        ready.signal()
        while true {
            CFRunLoopRun()
            Thread.sleep(forTimeInterval: 0.01)
        }
    }

    /// Install the swallowing key tap used by the review card. Returns success.
    func installReviewTap() -> Bool {
        guard let rl = runLoop else { return false }
        let done = DispatchSemaphore(value: 0)
        var ok = false
        CFRunLoopPerformBlock(rl, CFRunLoopMode.commonModes.rawValue) {
            if self.reviewTap == nil {
                let mask: CGEventMask = (CGEventMask(1) << CGEventMask(CGEventType.keyDown.rawValue))
                    | (CGEventMask(1) << CGEventMask(CGEventType.keyUp.rawValue))
                if let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap,
                                               eventsOfInterest: mask, callback: reviewCallback, userInfo: nil) {
                    let src = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0)
                    CFRunLoopAddSource(CFRunLoopGetCurrent(), src, .commonModes)
                    CGEvent.tapEnable(tap: tap, enable: true)
                    self.reviewTap = tap
                    self.reviewSource = src
                }
            }
            ok = self.reviewTap != nil
            Safety.shared.reviewTapActive = ok
            done.signal()
        }
        CFRunLoopWakeUp(rl)
        _ = done.wait(timeout: .now() + 2)
        return ok
    }

    func removeReviewTap() {
        guard let rl = runLoop else { return }
        let done = DispatchSemaphore(value: 0)
        CFRunLoopPerformBlock(rl, CFRunLoopMode.commonModes.rawValue) {
            if let tap = self.reviewTap {
                CGEvent.tapEnable(tap: tap, enable: false)
                if let src = self.reviewSource {
                    CFRunLoopRemoveSource(CFRunLoopGetCurrent(), src, .commonModes)
                }
                CFMachPortInvalidate(tap)
            }
            self.reviewTap = nil
            self.reviewSource = nil
            Safety.shared.reviewTapActive = false
            done.signal()
        }
        CFRunLoopWakeUp(rl)
        _ = done.wait(timeout: .now() + 2)
    }
}

private let kcPeriod: Int64 = 47
private let kcEscape: Int64 = 53
private let kcReturn: Int64 = 36
private let kcEnter: Int64 = 76

private func isTagged(_ e: CGEvent) -> Bool {
    e.getIntegerValueField(.eventSourceUserData) == deskdEventTag
}

private func activityKind(_ type: CGEventType) -> String {
    switch type {
    case .keyDown, .keyUp, .flagsChanged: return "key"
    case .scrollWheel: return "scroll"
    case .leftMouseDown, .rightMouseDown, .otherMouseDown: return "mouse_down"
    case .leftMouseUp, .rightMouseUp, .otherMouseUp: return "mouse_up"
    default: return "mouse_move"
    }
}

private func reviewKeyInput(_ type: CGEventType, _ event: CGEvent) -> ReviewKeyInput {
    let mods: CGEventFlags = [.maskCommand, .maskControl, .maskAlternate, .maskShift]
    return ReviewKeyInput(code: event.getIntegerValueField(.keyboardEventKeycode),
                          isDown: type == .keyDown,
                          autorepeat: event.getIntegerValueField(.keyboardEventAutorepeat) != 0,
                          modifiers: !event.flags.intersection(mods).isEmpty)
}

private func listenCallback(proxy: CGEventTapProxy, type: CGEventType, event: CGEvent,
                            refcon: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
        if let tap = TapThread.shared.listenTap {
            CGEvent.tapEnable(tap: tap, enable: true)
            Safety.shared.tapAlive = CGEvent.tapIsEnabled(tap: tap)
        }
        return Unmanaged.passUnretained(event)
    }
    if isTagged(event) { return Unmanaged.passUnretained(event) }
    let kind: String
    switch type {
    case .keyDown, .keyUp, .flagsChanged: kind = "key"
    case .scrollWheel: kind = "scroll"
    case .mouseMoved: kind = "move"       // the pointer drifting, no button held
    default: kind = "mouse"
    }
    Safety.shared.noteUserInput(kind: kind)
    Tracer.shared.observe(type: type, event: event)
    // Fallback when the swallowing review tap could not be installed: the
    // same key rules (ReviewKeyTracker) decide, but this listen-only tap
    // cannot keep the key from the app underneath.
    var reviewOutcome: ReviewKeyOutcome? = nil
    if (type == .keyDown || type == .keyUp) && !Safety.shared.reviewTapActive,
       let gate = Safety.shared.reviewKeyGate {
        let o = gate(reviewKeyInput(type, event))
        if o.handled { reviewOutcome = o }
    }
    if reviewOutcome?.activity ?? true {
        Overlay.noteReviewActivity(activityKind(type))
    }
    if type == .keyDown {
        let code = event.getIntegerValueField(.keyboardEventKeycode)
        let repeatFlag = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
        let f = event.flags
        if code == kcPeriod && f.contains(.maskCommand) && f.contains(.maskControl) && f.contains(.maskAlternate) {
            Safety.shared.latchStop(source: "hotkey")
        } else if code == kcEscape && !repeatFlag && reviewOutcome == nil {
            // An Escape the review card did not take counts toward the
            // triple-Escape stop.
            Safety.shared.noteEscape()
        }
    }
    return Unmanaged.passUnretained(event)
}

private func reviewCallback(proxy: CGEventTapProxy, type: CGEventType, event: CGEvent,
                            refcon: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
        if let tap = TapThread.shared.reviewTap { CGEvent.tapEnable(tap: tap, enable: true) }
        return Unmanaged.passUnretained(event)
    }
    if isTagged(event) { return Unmanaged.passUnretained(event) }
    guard type == .keyDown || type == .keyUp else { return Unmanaged.passUnretained(event) }
    guard let gate = Safety.shared.reviewKeyGate else { return Unmanaged.passUnretained(event) }
    let o = gate(reviewKeyInput(type, event))
    // Not a review key (or Return with a modifier): the listen tap sees it
    // as ordinary input.
    guard o.handled else { return Unmanaged.passUnretained(event) }
    guard o.swallow else {
        // Passed through to the app (the key-up of a press that started
        // before the card); the listen tap notes it as input.
        return Unmanaged.passUnretained(event)
    }
    // Swallowed events never reach the listen tap, so note them here.
    if type == .keyDown { Safety.shared.noteUserInput(kind: "key") }
    if o.activity { Overlay.noteReviewActivity("key") }
    // Swallow: neither an approval key nor an ignored Return / Escape ever
    // reaches the app underneath while the card is open.
    return nil
}
