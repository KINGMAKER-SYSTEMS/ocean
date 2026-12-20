import Foundation
import CoreGraphics
import AppKit

/// Thrown inside an action when the user (or a stop) interrupts it after it
/// has already posted something. Converted to `preempted: true` by `run`.
private struct Preempted: Error { let reason: String }

/// The single choke point for everything that acts on the machine.
///
/// Every acting method runs inside `InputGate.shared.run`, and the only code
/// in deskd that calls `CGEvent.post` is `post(_:_:)` and `releaseAll()` in
/// this file. `post` runs `checkpoint` (rules 1, 2, 4 and 7: user input,
/// stop latch, open review card, system prompt; secure input for keyboard
/// actions) immediately before every event; bounds (rule 6) are enforced by
/// the method validators below before `run`. The ordering of the checks is
/// `GatePolicy` in Policy.swift.
final class InputGate {
    static let shared = InputGate()

    enum Kind {
        case pointer    // move, click, drag, scroll
        case keyboard   // key, type
        case ax         // ax_press, ax_focus, menu_press
        case axValue    // ax_set_value (also refused under secure input)
        case app        // activate, open
    }

    /// Per-action context handed to the body.
    final class Ctx {
        let kind: Kind
        let userSeq: UInt64
        let stopSeq: UInt64
        let startMono = monoMs()
        var posted = 0
        var lastPostWall: Double = 0
        var lastPostMono: Double = 0
        init(kind: Kind, userSeq: UInt64, stopSeq: UInt64) {
            self.kind = kind
            self.userSeq = userSeq
            self.stopSeq = stopSeq
        }
    }

    private let actionLock = NSLock()
    private let heldLock = NSLock()
    private var heldButtons: [CGMouseButton: CGEventType] = [:]   // button -> its up type
    private var heldKeys: Set<CGKeyCode> = []
    private let source: CGEventSource?

    /// Set while an overlay review card is open: acting is refused.
    var reviewOpen: () -> Bool = { false }

    init() {
        source = CGEventSource(stateID: .privateState)
        source?.userData = deskdEventTag
        source?.localEventsSuppressionInterval = 0
    }

    // MARK: entry point

    /// Run one acting method. Checks the rules before anything happens,
    /// serialises actions, releases anything held on every exit path, and
    /// turns an interruption into `preempted: true`.
    func run(_ kind: Kind, _ body: (Ctx) throws -> JSON) throws -> JSON {
        let t0 = monoMs()
        guard actionLock.lock(before: Date(timeIntervalSinceNow: 9)) else {
            throw WireError("user_active", "another action is still running")
        }
        defer { actionLock.unlock() }
        let waited = monoMs() - t0
        let snap = Safety.shared.snapshot()
        let ctx = Ctx(kind: kind, userSeq: snap.userSeq, stopSeq: snap.stopSeq)
        try preflight(ctx, snap)
        do {
            var r = try body(ctx)
            releaseAll()
            r["ok"] = r["ok"] ?? true
            if waited >= 1 { r["waited_ms"] = Int(waited) }
            return r
        } catch let p as Preempted {
            releaseAll()
            let s = Safety.shared.snapshot()
            var r: JSON = ["ok": false, "preempted": true, "reason": p.reason, "posted": ctx.posted]
            if ctx.posted > 0 {
                r["last_post_ts"] = ctx.lastPostWall
                if p.reason == "user_input" {
                    // Positive: we posted after the user's event; negative: we stopped first.
                    r["preempt_ms"] = round1((ctx.lastPostWall - s.lastUserWall) * 1000)
                }
            }
            r["user_input_ts"] = s.lastUserWall
            return r
        } catch {
            releaseAll()
            throw error
        }
    }

    private func preflight(_ ctx: Ctx, _ snap: Safety.Snapshot) throws {
        let prompt = SystemPromptMonitor.shared.current()
        let review = reviewOpen()
        if let code = GatePolicy.preflightRefusal(stopped: snap.stopped, tapAlive: snap.tapAlive, systemPrompt: prompt,
                                                  idleMs: snap.idleMs, guardMs: snap.guardMs, reviewOpen: review) {
            switch code {
            case "stopped":
                throw WireError("stopped", "the stop latch is set; call resume")
            case "not_permitted":
                throw WireError("not_permitted", "user-input monitor is not running (Input Monitoring); refusing to act blind")
            case "system_prompt":
                throw WireError("system_prompt", "a macOS system prompt (\(prompt ?? "?")) is on screen; only the person may answer it")
            default:
                if snap.idleMs < snap.guardMs {
                    throw WireError("user_active", "user input \(Int(snap.idleMs)) ms ago (guard \(Int(snap.guardMs)) ms)")
                }
                throw WireError("user_active", "a review card is open; waiting on the user")
            }
        }
        switch ctx.kind {
        case .pointer, .keyboard:
            if !CGPreflightPostEventAccess() {
                throw WireError("not_permitted", "posting events is not permitted (Accessibility)")
            }
        case .ax, .axValue, .app:
            if !AXIsProcessTrusted() {
                throw WireError("not_permitted", "Accessibility permission not granted")
            }
        }
        if (ctx.kind == .keyboard || ctx.kind == .axValue) && secureInputEnabled() {
            throw WireError("secure_input", "secure input is on (a password field has focus)")
        }
    }

    /// Check the rules between parts of an action without posting.
    func checkpoint(_ ctx: Ctx) throws {
        let s = Safety.shared.snapshot()
        let prompt = SystemPromptMonitor.shared.current()
        if let reason = GatePolicy.interruption(stopped: s.stopped, userSeqChanged: s.userSeq != ctx.userSeq,
                                                idleMs: s.idleMs, guardMs: s.guardMs,
                                                systemPrompt: prompt, reviewOpen: reviewOpen()) {
            if ctx.posted == 0 {
                let code = GatePolicy.errorCode(forInterruption: reason)
                switch reason {
                case "stopped": throw WireError(code, "the stop latch is set")
                case "system_prompt": throw WireError(code, "a macOS system prompt (\(prompt ?? "?")) is on screen")
                case "review_open": throw WireError(code, "a review card opened; waiting on the user")
                default: throw WireError(code, "user input \(Int(s.idleMs)) ms ago")
                }
            }
            throw Preempted(reason: reason)
        }
        if ctx.kind == .keyboard && secureInputEnabled() {
            if ctx.posted == 0 { throw WireError("secure_input", "secure input is on") }
            throw WireError("secure_input", "secure input turned on mid-action after \(ctx.posted) events; stopped")
        }
    }

    /// Interruptible pause between parts of an action.
    func pause(_ ctx: Ctx, ms: Double) throws {
        if ms > 0 {
            _ = Safety.shared.interruptibleWait(ms: ms, userSeqAtStart: ctx.userSeq, stopSeqAtStart: ctx.stopSeq)
        }
        try checkpoint(ctx)
    }

    // MARK: the only posting functions

    private func post(_ ctx: Ctx, _ ev: CGEvent) throws {
        try checkpoint(ctx)
        ev.setIntegerValueField(.eventSourceUserData, value: deskdEventTag)
        trackHeld(ev)
        ev.post(tap: .cghidEventTap)
        ctx.posted += 1
        ctx.lastPostWall = wallNow()
        ctx.lastPostMono = monoMs()
    }

    private func trackHeld(_ ev: CGEvent) {
        heldLock.lock()
        defer { heldLock.unlock() }
        switch ev.type {
        case .leftMouseDown: heldButtons[.left] = .leftMouseUp
        case .rightMouseDown: heldButtons[.right] = .rightMouseUp
        case .otherMouseDown: heldButtons[.center] = .otherMouseUp
        case .leftMouseUp: heldButtons[.left] = nil
        case .rightMouseUp: heldButtons[.right] = nil
        case .otherMouseUp: heldButtons[.center] = nil
        case .keyDown:
            heldKeys.insert(CGKeyCode(truncatingIfNeeded: ev.getIntegerValueField(.keyboardEventKeycode)))
        case .keyUp:
            heldKeys.remove(CGKeyCode(truncatingIfNeeded: ev.getIntegerValueField(.keyboardEventKeycode)))
        default: break
        }
    }

    /// Release every button and key deskd is holding. Posts only "up" events
    /// for things deskd itself pressed, so it is allowed even when stopped.
    /// Safe to call from any thread, at exit and on crash paths.
    func releaseAll() {
        heldLock.lock()
        let buttons = heldButtons
        let keys = heldKeys
        heldButtons.removeAll()
        heldKeys.removeAll()
        heldLock.unlock()
        if buttons.isEmpty && keys.isEmpty { return }
        let loc = CGEvent(source: nil)?.location ?? .zero
        for (button, upType) in buttons {
            if let e = CGEvent(mouseEventSource: source, mouseType: upType, mouseCursorPosition: loc, mouseButton: button) {
                e.setIntegerValueField(.eventSourceUserData, value: deskdEventTag)
                e.post(tap: .cghidEventTap)
            }
        }
        for k in keys {
            if let e = CGEvent(keyboardEventSource: source, virtualKey: k, keyDown: false) {
                e.flags = []
                e.setIntegerValueField(.eventSourceUserData, value: deskdEventTag)
                e.post(tap: .cghidEventTap)
            }
        }
        dlog("released \(buttons.count) button(s), \(keys.count) key(s)")
    }

    // MARK: event builders (all go through post)

    func postMouse(_ ctx: Ctx, _ type: CGEventType, _ p: CGPoint, button: CGMouseButton = .left,
                   clickState: Int64 = 1, flags: CGEventFlags = []) throws {
        guard let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: button) else {
            throw WireError("internal", "could not create mouse event")
        }
        if type != .mouseMoved {
            e.setIntegerValueField(.mouseEventClickState, value: clickState)
        }
        e.flags = flags
        try post(ctx, e)
    }

    func postKey(_ ctx: Ctx, _ code: CGKeyCode, down: Bool, flags: CGEventFlags) throws {
        guard let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down) else {
            throw WireError("internal", "could not create key event")
        }
        e.flags = flags
        try post(ctx, e)
    }

    func postUnicode(_ ctx: Ctx, _ text: String) throws {
        let units = Array(text.utf16)
        guard !units.isEmpty else { return }
        for down in [true, false] {
            guard let e = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down) else {
                throw WireError("internal", "could not create key event")
            }
            e.flags = []
            units.withUnsafeBufferPointer { buf in
                if let base = buf.baseAddress {
                    e.keyboardSetUnicodeString(stringLength: buf.count, unicodeString: base)
                }
            }
            try post(ctx, e)
        }
    }

    func postScroll(_ ctx: Ctx, dx: Int32, dy: Int32) throws {
        guard let e = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2, wheel1: dy, wheel2: dx, wheel3: 0) else {
            throw WireError("internal", "could not create scroll event")
        }
        try post(ctx, e)
    }
}

// MARK: - Geometry and key tables

enum Screens {
    /// Union of all active display bounds, global top-left points.
    static func bounds() -> [CGRect] {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        return ids.prefix(Int(count)).map { CGDisplayBounds($0) }
    }

    static func contains(_ p: CGPoint) -> Bool {
        bounds().contains { $0.contains(p) }
    }

    static func requireOnScreen(_ p: CGPoint, _ what: String) throws {
        guard Screens.contains(p) else {
            throw badRequest("\(what) (\(Int(p.x)), \(Int(p.y))) is not on any display")
        }
    }
}

enum Keys {
    static let named: [String: CGKeyCode] = [
        "return": 36, "enter": 36, "kpenter": 76, "tab": 48, "space": 49, "delete": 51, "backspace": 51,
        "escape": 53, "esc": 53, "forwarddelete": 117, "del": 117, "home": 115, "end": 119,
        "pageup": 116, "pagedown": 121, "left": 123, "right": 124, "down": 125, "up": 126,
        "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97, "f7": 98, "f8": 100,
        "f9": 101, "f10": 109, "f11": 103, "f12": 111,
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
        "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21,
        "6": 22, "5": 23, "=": 24, "equal": 24, "9": 25, "7": 26, "-": 27, "minus": 27, "8": 28, "0": 29,
        "]": 30, "o": 31, "u": 32, "[": 33, "i": 34, "p": 35, "l": 37, "j": 38, "'": 39, "k": 40,
        ";": 41, "\\": 42, ",": 43, "comma": 43, "/": 44, "slash": 44, "n": 45, "m": 46, ".": 47, "period": 47,
        "`": 50, "grave": 50,
    ]

    static let modifiers: [String: (CGKeyCode, CGEventFlags)] = [
        "cmd": (55, .maskCommand), "command": (55, .maskCommand),
        "shift": (56, .maskShift),
        "alt": (58, .maskAlternate), "opt": (58, .maskAlternate), "option": (58, .maskAlternate),
        "ctrl": (59, .maskControl), "control": (59, .maskControl),
        "fn": (63, .maskSecondaryFn),
    ]

    struct Combo {
        var mods: [(CGKeyCode, CGEventFlags)]
        var key: CGKeyCode
        var flags: CGEventFlags
    }

    static func parse(_ combo: String) throws -> Combo {
        var s = combo.trimmingCharacters(in: .whitespaces).lowercased()
        guard !s.isEmpty, s.count <= 64 else { throw badRequest("empty or over-long key combo") }
        // A trailing "+" names the plus key itself ("cmd++" == "cmd+plus").
        if s.hasSuffix("+") { s = String(s.dropLast()) + "plus" }
        var parts = s.split(separator: "+", omittingEmptySubsequences: false).map(String.init)
        guard let keyName0 = parts.popLast(), !keyName0.isEmpty, !parts.contains(where: { $0.isEmpty }) else {
            throw badRequest("bad key combo '\(combo)'")
        }
        var keyName = keyName0
        s = parts.joined(separator: "+")
        var mods: [(CGKeyCode, CGEventFlags)] = []
        var flags: CGEventFlags = []
        if !s.isEmpty {
            for m in s.split(separator: "+").map(String.init) {
                guard let mod = modifiers[m] else { throw badRequest("unknown modifier '\(m)'") }
                if !flags.contains(mod.1) {
                    mods.append(mod)
                    flags.insert(mod.1)
                }
            }
        }
        if keyName == "plus" { keyName = "=" ; if !flags.contains(.maskShift) { mods.append((56, .maskShift)); flags.insert(.maskShift) } }
        guard let code = named[keyName] else { throw badRequest("unknown key '\(keyName)'") }
        return Combo(mods: mods, key: code, flags: flags)
    }
}

// MARK: - Acting methods

enum Acting {
    static func point(_ p: Params, _ xk: String = "x", _ yk: String = "y") throws -> CGPoint {
        CGPoint(x: try p.reqDouble(xk), y: try p.reqDouble(yk))
    }

    /// Optional deskd extension: refuse if the window under the point does not
    /// belong to `expect_pid` (protects against clicking the wrong app).
    static func checkTarget(_ p: Params, at pt: CGPoint?) throws {
        guard let pid = try p.int("expect_pid") else { return }
        if let pt = pt {
            let owner = WindowInfo.hitPid(at: pt)
            guard owner == Int32(pid) else {
                throw WireError("target_mismatch", "window under (\(Int(pt.x)), \(Int(pt.y))) belongs to pid \(owner.map(String.init) ?? "none"), not \(pid)")
            }
        } else {
            let front = onMain { NSWorkspace.shared.frontmostApplication?.processIdentifier }
            guard front == Int32(pid) else {
                throw WireError("target_mismatch", "frontmost app is pid \(front.map { String($0) } ?? "none"), not \(pid)")
            }
        }
    }

    static func currentPointer() -> CGPoint { CGEvent(source: nil)?.location ?? .zero }

    static func move(_ p: Params) throws -> JSON {
        let to = try point(p)
        try Screens.requireOnScreen(to, "point")
        let dur = try p.double("duration_ms") ?? 0
        guard dur >= 0, dur <= 5000 else { throw badRequest("duration_ms must be within 0..5000") }
        return try InputGate.shared.run(.pointer) { ctx in
            try glide(ctx, to: to, durationMs: dur, type: .mouseMoved, button: .left)
            return [:]
        }
    }

    /// Animate the pointer to `to` in ~8 ms steps (single event if duration 0).
    static func glide(_ ctx: InputGate.Ctx, to: CGPoint, durationMs: Double, type: CGEventType, button: CGMouseButton) throws {
        let from = currentPointer()
        let steps = max(1, Int(durationMs / 8))
        let stepMs = steps > 1 ? durationMs / Double(steps) : 0
        for i in 1...steps {
            let t = Double(i) / Double(steps)
            let e = t < 0.5 ? 2 * t * t : 1 - pow(-2 * t + 2, 2) / 2
            let q = CGPoint(x: from.x + (to.x - from.x) * e, y: from.y + (to.y - from.y) * e)
            try InputGate.shared.postMouse(ctx, type, i == steps ? to : q, button: button)
            if i < steps { try InputGate.shared.pause(ctx, ms: stepMs) }
        }
    }

    static func buttonTypes(_ name: String) -> (CGMouseButton, CGEventType, CGEventType, CGEventType) {
        switch name {
        case "right": return (.right, .rightMouseDown, .rightMouseUp, .rightMouseDragged)
        case "middle": return (.center, .otherMouseDown, .otherMouseUp, .otherMouseDragged)
        default: return (.left, .leftMouseDown, .leftMouseUp, .leftMouseDragged)
        }
    }

    static func flags(_ mods: [String]) throws -> CGEventFlags {
        var f: CGEventFlags = []
        for m in mods {
            guard let mod = Keys.modifiers[m.lowercased()] else { throw badRequest("unknown modifier '\(m)'") }
            f.insert(mod.1)
        }
        return f
    }

    static func click(_ p: Params) throws -> JSON {
        let at = try point(p)
        try Screens.requireOnScreen(at, "point")
        let bname = try p.oneOf("button", ["left", "right", "middle"], default: "left") ?? "left"
        let count = try p.int("count") ?? 1
        guard (1...3).contains(count) else { throw badRequest("count must be 1..3") }
        let f = try flags(try p.stringArray("modifiers") ?? [])
        let (button, down, up, _) = buttonTypes(bname)
        return try InputGate.shared.run(.pointer) { ctx in
            // Target check after the safety preflight, right before posting.
            try checkTarget(p, at: at)
            try InputGate.shared.postMouse(ctx, .mouseMoved, at, button: button, flags: f)
            try InputGate.shared.pause(ctx, ms: 12)
            for n in 1...count {
                try InputGate.shared.postMouse(ctx, down, at, button: button, clickState: Int64(n), flags: f)
                try InputGate.shared.pause(ctx, ms: 8)
                try InputGate.shared.postMouse(ctx, up, at, button: button, clickState: Int64(n), flags: f)
                if n < count { try InputGate.shared.pause(ctx, ms: 30) }
            }
            return ["posted_ts": ctx.lastPostWall]
        }
    }

    static func drag(_ p: Params) throws -> JSON {
        guard let f = try p.numbers("from", count: 2), let t = try p.numbers("to", count: 2) else {
            throw badRequest("drag needs 'from' and 'to' as [x, y]")
        }
        let from = CGPoint(x: f[0], y: f[1]), to = CGPoint(x: t[0], y: t[1])
        try Screens.requireOnScreen(from, "from")
        try Screens.requireOnScreen(to, "to")
        let dur = try p.double("duration_ms") ?? 300
        guard dur >= 0, dur <= 5000 else { throw badRequest("duration_ms must be within 0..5000") }
        // A drag and drop needs time at both ends: the app picks the item up
        // a moment after the button goes down, and takes the drop only once
        // the pointer has rested over the place it is dropped on.
        let hold = try p.double("hold_ms") ?? 40
        let dwell = try p.double("dwell_ms") ?? 20
        guard hold >= 0, hold <= 2000, dwell >= 0, dwell <= 2000 else {
            throw badRequest("hold_ms and dwell_ms must be within 0..2000")
        }
        let bname = try p.oneOf("button", ["left", "right", "middle"], default: "left") ?? "left"
        let (button, down, up, dragged) = buttonTypes(bname)
        return try InputGate.shared.run(.pointer) { ctx in
            // Target check after the safety preflight, right before posting.
            try checkTarget(p, at: from)
            try InputGate.shared.postMouse(ctx, .mouseMoved, from, button: button)
            try InputGate.shared.pause(ctx, ms: 15)
            try InputGate.shared.postMouse(ctx, down, from, button: button)
            try InputGate.shared.pause(ctx, ms: hold)
            if hold >= 100 {
                // a first short move starts the app's drag; then it gets a beat to begin
                let dx = to.x - from.x, dy = to.y - from.y
                let len = max(1, (dx * dx + dy * dy).squareRoot())
                let step = min(6, len / 2)
                let first = CGPoint(x: from.x + dx / len * step, y: from.y + dy / len * step)
                try InputGate.shared.postMouse(ctx, dragged, first, button: button)
                try InputGate.shared.pause(ctx, ms: 60)
            }
            try glide(ctx, to: to, durationMs: max(16, dur), type: dragged, button: button)
            if dwell >= 100 {
                // rest on the drop target, with one more event so it registers the hover
                try InputGate.shared.pause(ctx, ms: dwell / 2)
                try InputGate.shared.postMouse(ctx, dragged, to, button: button)
                try InputGate.shared.pause(ctx, ms: dwell / 2)
            } else {
                try InputGate.shared.pause(ctx, ms: dwell)
            }
            try InputGate.shared.postMouse(ctx, up, to, button: button)
            return [:]
        }
    }

    static func scroll(_ p: Params) throws -> JSON {
        let at = try point(p)
        try Screens.requireOnScreen(at, "point")
        let dx = try p.int("dx") ?? 0
        let dy = try p.int("dy") ?? 0
        guard abs(dx) <= 200, abs(dy) <= 200 else { throw badRequest("dx/dy limited to 200 lines") }
        return try InputGate.shared.run(.pointer) { ctx in
            // Target check after the safety preflight, right before posting.
            try checkTarget(p, at: at)
            try InputGate.shared.postMouse(ctx, .mouseMoved, at)
            try InputGate.shared.pause(ctx, ms: 10)
            // Positive dy scrolls the content down (reveals what is below),
            // which is a negative wheel delta in Quartz terms.
            var remY = dy, remX = dx
            while remY != 0 || remX != 0 {
                let sy = max(-10, min(10, remY)), sx = max(-10, min(10, remX))
                try InputGate.shared.postScroll(ctx, dx: Int32(-sx), dy: Int32(-sy))
                remY -= sy
                remX -= sx
                if remY != 0 || remX != 0 { try InputGate.shared.pause(ctx, ms: 10) }
            }
            return [:]
        }
    }

    static func key(_ p: Params) throws -> JSON {
        let combo = try Keys.parse(try p.reqString("combo"))
        return try InputGate.shared.run(.keyboard) { ctx in
            // Target check after the safety preflight, right before posting.
            try checkTarget(p, at: nil)
            try pressCombo(ctx, combo)
            return [:]
        }
    }

    static func pressCombo(_ ctx: InputGate.Ctx, _ combo: Keys.Combo) throws {
        var f: CGEventFlags = []
        for (code, flag) in combo.mods {
            f.insert(flag)
            try InputGate.shared.postKey(ctx, code, down: true, flags: f)
        }
        try InputGate.shared.postKey(ctx, combo.key, down: true, flags: f)
        try InputGate.shared.pause(ctx, ms: 6)
        try InputGate.shared.postKey(ctx, combo.key, down: false, flags: f)
        for (code, flag) in combo.mods.reversed() {
            f.remove(flag)
            try InputGate.shared.postKey(ctx, code, down: false, flags: f)
        }
    }

    static func type(_ p: Params) throws -> JSON {
        let text = try p.reqString("text")
        let chars = Array(text)
        guard chars.count <= 2000, text.utf16.count <= 4000 else { throw badRequest("type refuses more than 2000 characters") }
        let interval = try p.double("interval_ms") ?? 4
        guard interval >= 0, interval <= 1000 else { throw badRequest("interval_ms must be within 0..1000") }
        // Rule 4: nothing but a review blocks longer than 10 s.
        let estimate = Double(chars.count) * (interval + 0.6)
        guard estimate <= 9500 else { throw badRequest("text at this interval would take ~\(Int(estimate)) ms (> 9.5 s)") }
        return try InputGate.shared.run(.keyboard) { ctx in
            // Target check after the safety preflight, right before posting.
            try checkTarget(p, at: nil)
            var typed = 0
            for ch in chars {
                switch ch {
                case "\n", "\r\n", "\r":
                    try pressCombo(ctx, Keys.Combo(mods: [], key: 36, flags: []))
                case "\t":
                    try pressCombo(ctx, Keys.Combo(mods: [], key: 48, flags: []))
                default:
                    try InputGate.shared.postUnicode(ctx, String(ch))
                }
                typed += 1
                try InputGate.shared.pause(ctx, ms: interval)
            }
            return ["typed": typed]
        }
    }
}

/// On-screen window lookup via the window server (no AX round trips).
enum WindowInfo {
    /// The process that would receive a click at `p`. Uses the accessibility
    /// hit test, which follows mouse-event routing and so passes through
    /// other apps' click-through overlays; falls back to the window list.
    static func hitPid(at p: CGPoint) -> Int32? {
        var el: AXUIElement?
        if AXUIElementCopyElementAtPosition(AX.systemWide, Float(p.x), Float(p.y), &el) == .success, let e = el {
            var pid: pid_t = 0
            if AXUIElementGetPid(e, &pid) == .success { return pid }
        }
        return ownerPid(at: p, includeSelf: true)
    }

    /// Owner pid of the frontmost visible window containing `p`, skipping
    /// deskd's own overlay windows.
    static func ownerPid(at p: CGPoint, includeSelf: Bool = false) -> Int32? {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        let me = getpid()
        for w in list {
            guard let pid = (w[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value else { continue }
            if pid == me && !includeSelf { continue }
            let alpha = (w[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1
            if alpha <= 0.01 { continue }
            guard let bd = w[kCGWindowBounds as String] as? NSDictionary,
                  let r = CGRect(dictionaryRepresentation: bd as CFDictionary) else { continue }
            if r.contains(p) { return pid }
        }
        return nil
    }
}
