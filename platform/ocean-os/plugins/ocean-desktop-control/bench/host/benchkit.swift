// benchkit: read-mostly helper for the bench harness.
//
// Every subcommand prints one JSON object (or JSON lines for `watch`) to stdout.
// Nothing here ever asks macOS for a permission: each capability is preflighted
// with a no-prompt API and the command fails with {"error": "not_permitted"} instead.
//
//   trust                         which capabilities this process already has
//   apps                          running regular apps
//   windows                       on-screen windows (owner, pid, number, layer, bounds)
//   ax-windows <bundle>           AX windows of an app: title, document, frame
//   ax-dump <bundle> [--title T] [--max N]   flat AX tree of matching windows
//   ax-menu <bundle> <menu> <item>           mark character of a menu item (read-only)
//   ax-close <bundle> (--document-prefix P | --title T [--frame x,y,w,h] | --born-after EPOCH) [--discard]
//       --born-after: windows whose document is a file created at or after that time
//       (a new document an app saved on its own, such as iWork into iCloud Drive)
//                                 P matches a document at or under folder P (never a sibling
//                                 whose name only starts the same); with --frame a title
//                                 match also needs that window frame (within 2 points)
//   quit <bundle> [--force]       terminate an app this run launched; --force: if it is still
//                                 running after the polite wait (an alert open), force it
//   pdf-info <file>               pages: rotation, size, text
//   img-info <file> [--grid N]    pixel size and an N x N grid of RGBA samples
//   make-photo <out.jpg> --date "YYYY:MM:DD HH:MM:SS" [--rgb r,g,b] [--size WxH]
//                                 a JPEG with EXIF DateTimeOriginal (fixture builder)
//   post click X Y | post type TEXT | post scroll X Y DY | post move X Y
//                                 real-looking user input (untagged) for takeover tasks
//   watch [--screen] [--trace] [--moves]
//                                 activity observer, JSON lines until stdin closes.
//                                 --trace adds a listen-only event tap that reports
//                                 every input event with its posting pid, in the
//                                 same shape as deskd's `trace` (PROTOCOL.md), but
//                                 it also sees deskd's own events, so the pilot and
//                                 an external assistant are timed the same way.
import AppKit
import ApplicationServices
import CoreGraphics
import CoreMedia
import Foundation
import ImageIO
import PDFKit
import ScreenCaptureKit
import UniformTypeIdentifiers

setvbuf(stdout, nil, _IOLBF, 0)

func emit(_ obj: Any) {
    if let d = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]),
       let s = String(data: d, encoding: .utf8) {
        print(s)
    }
}

func fail(_ code: String, _ msg: String = "") -> Never {
    emit(["error": code, "message": msg])
    exit(code == "not_permitted" ? 3 : 2)
}

func now() -> Double { Date().timeIntervalSince1970 }

var args = Array(CommandLine.arguments.dropFirst())
guard !args.isEmpty else { fail("bad_request", "usage: benchkit <command> ...") }
let cmd = args.removeFirst()

func opt(_ name: String) -> String? {
    if let i = args.firstIndex(of: name), i + 1 < args.count { return args[i + 1] }
    return nil
}
func flag(_ name: String) -> Bool { args.contains(name) }

func axTrusted() -> Bool {
    let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
    return AXIsProcessTrustedWithOptions([key: false] as CFDictionary)
}

// MARK: AX helpers

func axAttr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v : nil
}

func axString(_ el: AXUIElement, _ name: String) -> String? {
    guard let v = axAttr(el, name) else { return nil }
    if let s = v as? String { return s }
    if let n = v as? NSNumber { return n.stringValue }
    if let u = v as? URL { return u.absoluteString }
    return nil
}

func axFrame(_ el: AXUIElement) -> [Double]? {
    guard let p = axAttr(el, kAXPositionAttribute), let s = axAttr(el, kAXSizeAttribute) else { return nil }
    var pt = CGPoint.zero, sz = CGSize.zero
    AXValueGetValue(p as! AXValue, .cgPoint, &pt)
    AXValueGetValue(s as! AXValue, .cgSize, &sz)
    return [Double(pt.x), Double(pt.y), Double(sz.width), Double(sz.height)]
}

func axChildren(_ el: AXUIElement) -> [AXUIElement] {
    (axAttr(el, kAXChildrenAttribute) as? [AXUIElement]) ?? []
}

func runningApps(_ bundle: String) -> [NSRunningApplication] {
    NSRunningApplication.runningApplications(withBundleIdentifier: bundle)
}

func axWindows(_ bundle: String) -> [(AXUIElement, [String: Any])] {
    var out: [(AXUIElement, [String: Any])] = []
    for app in runningApps(bundle) {
        let ax = AXUIElementCreateApplication(app.processIdentifier)
        let wins = (axAttr(ax, kAXWindowsAttribute) as? [AXUIElement]) ?? []
        for (i, w) in wins.enumerated() {
            var info: [String: Any] = ["index": i, "pid": Int(app.processIdentifier)]
            info["title"] = axString(w, kAXTitleAttribute) ?? ""
            info["document"] = axString(w, kAXDocumentAttribute) ?? ""
            info["subrole"] = axString(w, kAXSubroleAttribute) ?? ""
            if let f = axFrame(w) { info["frame"] = f }
            out.append((w, info))
        }
    }
    return out
}

func dumpTree(_ root: AXUIElement, max: Int) -> [[String: Any]] {
    var out: [[String: Any]] = []
    var queue: [(AXUIElement, Int, Int)] = [(root, -1, 0)]
    var head = 0
    while head < queue.count && out.count < max {
        let (el, parent, depth) = queue[head]; head += 1
        let id = out.count
        var n: [String: Any] = ["id": id, "parent": parent, "depth": depth]
        n["role"] = axString(el, kAXRoleAttribute) ?? ""
        for (k, a) in [("subrole", kAXSubroleAttribute), ("title", kAXTitleAttribute),
                       ("value", kAXValueAttribute), ("description", kAXDescriptionAttribute),
                       ("identifier", kAXIdentifierAttribute)] {
            if let s = axString(el, a), !s.isEmpty { n[k] = String(s.prefix(400)) }
        }
        if let sel = axAttr(el, kAXSelectedAttribute) as? Bool, sel { n["selected"] = true }
        if let f = axFrame(el) { n["frame"] = f }
        out.append(n)
        if depth < 40 { for c in axChildren(el) { queue.append((c, id, depth + 1)) } }
    }
    return out
}

func press(_ el: AXUIElement) -> Bool { AXUIElementPerformAction(el, kAXPressAction as CFString) == .success }

func findButton(_ root: AXUIElement, titles: [String], depth: Int = 0) -> AXUIElement? {
    if depth > 12 { return nil }
    for c in axChildren(root) {
        if axString(c, kAXRoleAttribute) == "AXButton",
           let t = axString(c, kAXTitleAttribute), titles.contains(where: { t.hasPrefix($0) }) { return c }
        if let f = findButton(c, titles: titles, depth: depth + 1) { return f }
    }
    return nil
}

/// The button that discards, looked for only inside a sheet or dialog attached to the
/// window: a toolbar button that happens to be called "Delete" is never pressed.
func findDiscardButton(_ window: AXUIElement) -> AXUIElement? {
    let titles = ["Don\u{2019}t Save", "Don't Save", "Delete"]
    for c in axChildren(window) where ["AXSheet", "AXDialog"].contains(axString(c, kAXRoleAttribute) ?? "") {
        if let b = findButton(c, titles: titles) { return b }
    }
    return nil
}

/// The Cancel button of the innermost sheet or alert attached to a window ("Replace?" on
/// top of an export panel): the one that is taking input. Cancel changes nothing.
func findCancelButton(_ window: AXUIElement) -> AXUIElement? {
    var inner: AXUIElement? = nil
    var at = window
    for _ in 0..<4 {
        guard let s = axChildren(at).first(where: { ["AXSheet", "AXDialog"].contains(axString($0, kAXRoleAttribute) ?? "") }) else { break }
        inner = s
        at = s
    }
    guard let sheet = inner else { return nil }
    return findButton(sheet, titles: ["Cancel"])
}

// MARK: activity observer

/// Watches for signs of an assistant at work without asking for any permission:
/// pointer position, input-event recency (CGEventSource), the on-screen window
/// set and the frontmost app. With --screen and an existing Screen Recording
/// grant it also streams a 32x18 screen-change fraction and the system audio
/// level via ScreenCaptureKit (used for "sign of life" and "stop to silence").
final class Watcher: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    static let shared = Watcher()
    var lastPos = CGPoint(x: -1, y: -1)
    var lastMoveEmit = 0.0
    var lastSince: [UInt32: Double] = [:]
    var windows: [Int: [String: Any]] = [:]
    var stream: SCStream?
    var prevGrid: [Double] = []
    var soundOn = false
    var lastLoud = 0.0
    let q = DispatchQueue(label: "bench.watch")

    let kinds: [(CGEventType, String)] = [(.leftMouseDown, "mouse_down"), (.rightMouseDown, "mouse_down"),
                                          (.otherMouseDown, "mouse_down"), (.keyDown, "key"),
                                          (.scrollWheel, "scroll"), (.leftMouseDragged, "drag")]

    func start(screen: Bool) {
        emit(["event": "watch_started", "ts": now(), "screen_requested": screen,
              "screen_permitted": CGPreflightScreenCaptureAccess()])
        for (t, _) in kinds { lastSince[t.rawValue] = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: t) }
        snapshotWindows(initial: true)
        Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in self.tickInput() }
        Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in self.snapshotWindows(initial: false) }
        NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { n in
            let app = n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            emit(["event": "frontmost", "ts": now(), "name": app?.localizedName ?? "", "bundle": app?.bundleIdentifier ?? ""])
        }
        if screen && CGPreflightScreenCaptureAccess() { startStream() }
    }

    func tickInput() {
        let t = now()
        if let p = CGEvent(source: nil)?.location, p != lastPos {
            if lastPos.x >= 0 && t - lastMoveEmit > 0.05 {
                emit(["event": "pointer", "ts": t, "x": Double(p.x), "y": Double(p.y)])
                lastMoveEmit = t
            }
            lastPos = p
        }
        for (type, name) in kinds {
            let s = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: type)
            if let prev = lastSince[type.rawValue], s + 0.005 < prev {
                emit(["event": "input", "kind": name, "ts": t - s])
            }
            lastSince[type.rawValue] = s
        }
    }

    func snapshotWindows(initial: Bool) {
        let list = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
        var cur: [Int: [String: Any]] = [:]
        for w in list {
            let num = w[kCGWindowNumber as String] as? Int ?? 0
            cur[num] = ["owner": w[kCGWindowOwnerName as String] ?? "", "pid": w[kCGWindowOwnerPID as String] ?? 0,
                        "layer": w[kCGWindowLayer as String] ?? 0, "number": num,
                        "bounds": w[kCGWindowBounds as String] ?? [:]]
        }
        if !initial {
            let t = now()
            for (k, v) in cur where windows[k] == nil { var e = v; e["event"] = "window_new"; e["ts"] = t; emit(e) }
            for (k, v) in windows where cur[k] == nil { var e = v; e["event"] = "window_gone"; e["ts"] = t; emit(e) }
        }
        windows = cur
    }

    func startStream() {
        SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: true) { content, err in
            guard let content = content, let display = content.displays.first else {
                emit(["event": "screen_error", "ts": now(), "message": err?.localizedDescription ?? "no display"])
                return
            }
            let filter = SCContentFilter(display: display, excludingWindows: [])
            let cfg = SCStreamConfiguration()
            cfg.width = 192; cfg.height = 108
            cfg.minimumFrameInterval = CMTime(value: 1, timescale: 10)
            cfg.pixelFormat = kCVPixelFormatType_32BGRA
            cfg.showsCursor = true
            cfg.capturesAudio = true
            cfg.excludesCurrentProcessAudio = true
            let s = SCStream(filter: filter, configuration: cfg, delegate: self)
            do {
                try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.q)
                try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: self.q)
            } catch { emit(["event": "screen_error", "ts": now(), "message": "\(error)"]); return }
            s.startCapture { e in
                emit(["event": e == nil ? "screen_started" : "screen_error", "ts": now(), "message": e.map { "\($0)" } ?? ""])
            }
            self.stream = s
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        let t = now()
        if type == .screen {
            guard let px = CMSampleBufferGetImageBuffer(sb) else { return }
            CVPixelBufferLockBaseAddress(px, .readOnly)
            defer { CVPixelBufferUnlockBaseAddress(px, .readOnly) }
            guard let base = CVPixelBufferGetBaseAddress(px) else { return }
            let w = CVPixelBufferGetWidth(px), h = CVPixelBufferGetHeight(px), bpr = CVPixelBufferGetBytesPerRow(px)
            let p = base.assumingMemoryBound(to: UInt8.self)
            var grid = [Double](repeating: 0, count: 32 * 18)
            for gy in 0..<18 {
                for gx in 0..<32 {
                    let x = min(w - 1, gx * w / 32 + w / 64), y = min(h - 1, gy * h / 18 + h / 36)
                    let o = y * bpr + x * 4
                    grid[gy * 32 + gx] = 0.114 * Double(p[o]) + 0.587 * Double(p[o + 1]) + 0.299 * Double(p[o + 2])
                }
            }
            if prevGrid.count == grid.count {
                var changed = 0
                for i in 0..<grid.count where abs(grid[i] - prevGrid[i]) > 6 { changed += 1 }
                if changed > 0 { emit(["event": "screen_change", "ts": t, "change": Double(changed) / Double(grid.count)]) }
            }
            prevGrid = grid
        } else if type == .audio {
            guard let block = CMSampleBufferGetDataBuffer(sb) else { return }
            var len = 0
            var ptr: UnsafeMutablePointer<Int8>?
            CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &len, dataPointerOut: &ptr)
            guard let raw = ptr, len >= 4 else { return }
            let n = len / 4
            let f = UnsafeRawPointer(raw).assumingMemoryBound(to: Float.self)
            var sum: Double = 0
            for i in 0..<n { sum += Double(f[i] * f[i]) }
            let db = 10 * log10(max(sum / Double(n), 1e-12))
            if db > -50 {
                lastLoud = t
                if !soundOn { soundOn = true; emit(["event": "sound_on", "ts": t, "db": db]) }
            } else if soundOn && t - lastLoud > 0.3 {
                soundOn = false
                emit(["event": "sound_off", "ts": lastLoud])
            }
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        emit(["event": "screen_error", "ts": now(), "message": "\(error)"])
    }
}

// MARK: input tracer (listen-only tap; needs the existing Input Monitoring grant)

var traceMoves = false
var lastTraceMove = 0.0
var procNames: [Int32: String] = [:]

func procName(_ pid: Int32) -> String {
    if pid == 0 { return "" }
    if let n = procNames[pid] { return n }
    var buf = [CChar](repeating: 0, count: 1024)
    let n = proc_pidpath(pid, &buf, 1024) > 0 ? (String(cString: buf) as NSString).lastPathComponent : "?"
    procNames[pid] = n
    return n
}

func startTrace() -> Bool {
    guard CGPreflightListenEventAccess() else {
        emit(["event": "trace_error", "ts": now(), "message": "input monitoring not granted"]); return false
    }
    let types: [CGEventType] = [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .otherMouseDown,
                                .keyDown, .scrollWheel, .mouseMoved, .leftMouseDragged]
    var mask: CGEventMask = 0
    for t in types { mask |= (1 << CGEventMask(t.rawValue)) }
    let cb: CGEventTapCallBack = { _, type, ev, _ in
        let t = now()
        var kind = ""
        switch type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown: kind = "mouse_down"
        case .leftMouseUp, .rightMouseUp: kind = "mouse_up"
        case .keyDown: kind = "key_down"
        case .scrollWheel: kind = "scroll"
        case .mouseMoved, .leftMouseDragged:
            kind = type == .leftMouseDragged ? "drag" : "mouse_move"
            if kind == "mouse_move" && (!traceMoves || t - lastTraceMove < 0.05) { return Unmanaged.passUnretained(ev) }
            lastTraceMove = t
        default: return Unmanaged.passUnretained(ev)
        }
        let pid = Int32(ev.getIntegerValueField(.eventSourceUnixProcessID))
        let loc = ev.location
        // Key codes and characters are never reported: only the fact of a key event.
        emit(["event": "input", "ts": t, "kind": kind, "x": Double(loc.x), "y": Double(loc.y),
              "synthetic": pid != 0, "source_pid": Int(pid), "source_name": procName(pid),
              "user_data": ev.getIntegerValueField(.eventSourceUserData) != 0])
        return Unmanaged.passUnretained(ev)
    }
    guard let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .tailAppendEventTap, options: .listenOnly,
                                      eventsOfInterest: mask, callback: cb, userInfo: nil) else {
        emit(["event": "trace_error", "ts": now(), "message": "tap create failed"]); return false
    }
    let src = CFMachPortCreateRunLoopSource(nil, tap, 0)
    CFRunLoopAddSource(CFRunLoopGetMain(), src, .commonModes)
    CGEvent.tapEnable(tap: tap, enable: true)
    emit(["event": "trace_started", "ts": now(), "moves": traceMoves])
    return true
}

// MARK: commands

switch cmd {
case "idle":
    // Seconds since the last hardware (human) input of any kind. Read-only; needs no permission.
    let kinds: [CGEventType] = [.mouseMoved, .leftMouseDown, .rightMouseDown, .keyDown, .scrollWheel, .leftMouseDragged]
    let idle = kinds.map { CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: $0) }.min() ?? 0
    emit(["idle_s": idle])

case "trust":
    emit(["ax": axTrusted(), "screen": CGPreflightScreenCaptureAccess(),
          "post": CGPreflightPostEventAccess(), "listen": CGPreflightListenEventAccess()])

case "apps":
    let apps = NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular }
    emit(["apps": apps.map { ["name": $0.localizedName ?? "", "bundle": $0.bundleIdentifier ?? "",
                               "pid": Int($0.processIdentifier), "frontmost": $0.isActive] }])

case "windows":
    let list = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
    emit(["windows": list.map { w -> [String: Any] in
        ["owner": w[kCGWindowOwnerName as String] ?? "", "pid": w[kCGWindowOwnerPID as String] ?? 0,
         "number": w[kCGWindowNumber as String] ?? 0, "layer": w[kCGWindowLayer as String] ?? 0,
         "name": w[kCGWindowName as String] ?? "", "bounds": w[kCGWindowBounds as String] ?? [:]]
    }])

case "ax-windows":
    guard args.count >= 1 else { fail("bad_request", "ax-windows <bundle>") }
    guard axTrusted() else { fail("not_permitted", "accessibility") }
    emit(["windows": axWindows(args[0]).map { $0.1 }])

case "ax-dump":
    guard args.count >= 1 else { fail("bad_request", "ax-dump <bundle>") }
    guard axTrusted() else { fail("not_permitted", "accessibility") }
    let maxN = Int(opt("--max") ?? "4000") ?? 4000
    let title = opt("--title")
    var wins: [[String: Any]] = []
    for (w, info) in axWindows(args[0]) {
        if let t = title, !((info["title"] as? String ?? "").contains(t)) { continue }
        var i = info
        i["nodes"] = dumpTree(w, max: maxN)
        wins.append(i)
    }
    emit(["windows": wins])

case "ax-menu":
    guard args.count >= 3 else { fail("bad_request", "ax-menu <bundle> <menu> <item>") }
    guard axTrusted() else { fail("not_permitted", "accessibility") }
    guard let app = runningApps(args[0]).first else { fail("not_found", "app") }
    let ax = AXUIElementCreateApplication(app.processIdentifier)
    guard let bar = axAttr(ax, kAXMenuBarAttribute) else { fail("not_found", "menu bar") }
    var result: [String: Any] = ["found": false]
    for top in axChildren(bar as! AXUIElement) where axString(top, kAXTitleAttribute) == args[1] {
        for menu in axChildren(top) {
            for item in axChildren(menu) where axString(item, kAXTitleAttribute) == args[2] {
                result = ["found": true, "mark": axString(item, kAXMenuItemMarkCharAttribute) ?? "",
                          "enabled": (axAttr(item, kAXEnabledAttribute) as? Bool) ?? false]
            }
        }
    }
    emit(result)

case "ax-close":
    guard args.count >= 1 else { fail("bad_request", "ax-close <bundle> ...") }
    guard axTrusted() else { fail("not_permitted", "accessibility") }
    let prefix = opt("--document-prefix"), title = opt("--title")
    let wantFrame = opt("--frame").map { $0.split(separator: ",").compactMap { Double($0) } }
    if let f = wantFrame, f.count != 4 { fail("bad_request", "--frame x,y,w,h") }
    // A document is a path or a file URL; compare whole path components only.
    func docPath(_ raw: String) -> String {
        if raw.hasPrefix("file://"), let u = URL(string: raw) { return u.path }
        return raw.removingPercentEncoding ?? raw
    }
    let bornAfter = opt("--born-after").flatMap { Double($0) }
    var root = prefix.map { docPath($0) } ?? ""
    while root.count > 1 && root.hasSuffix("/") { root.removeLast() }
    var closed: [String] = []
    var documents: [String] = []
    for (w, info) in axWindows(args[0]) {
        let doc = docPath(info["document"] as? String ?? "")
        let t = info["title"] as? String ?? ""
        var match = false
        if !root.isEmpty, !doc.isEmpty, (doc + "/").contains(root + "/") { match = true }
        if let tt = title, t == tt {
            if let f = wantFrame {
                if let have = info["frame"] as? [Double], have.count == 4,
                   zip(have, f).allSatisfy({ abs($0 - $1) <= 2 }) { match = true }
            } else { match = true }
        }
        if let t0 = bornAfter, !doc.isEmpty,
           let attrs = try? FileManager.default.attributesOfItem(atPath: doc),
           let made = attrs[.creationDate] as? Date, made.timeIntervalSince1970 >= t0 { match = true }
        if !match { continue }
        // A sheet or alert left open on the window (an export panel, "Replace?") blocks its
        // close button; the app then has to be forced to quit and brings the window back.
        for _ in 0..<4 {
            guard let c = findCancelButton(w) else { break }
            _ = press(c)
            usleep(400_000)
        }
        if let btn = axAttr(w, kAXCloseButtonAttribute) {
            _ = press(btn as! AXUIElement)
            closed.append(t)
            if !doc.isEmpty { documents.append(doc) }
            if flag("--discard") {
                // A "save changes?" sheet may appear; only ever discard for scratch documents.
                for _ in 0..<20 {
                    usleep(100_000)
                    if axAttr(w, kAXRoleAttribute) == nil { break }   // the window is gone: no sheet
                    if let b = findDiscardButton(w) { _ = press(b); break }
                }
            }
        }
    }
    emit(["closed": closed, "documents": documents])

case "quit":
    guard args.count >= 1 else { fail("bad_request", "quit <bundle> [--force]") }
    let apps = runningApps(args[0])
    for a in apps { a.terminate() }
    func alive() -> Bool { runningApps(args[0]).contains(where: { !$0.isTerminated }) }
    var waited = 0
    while waited < 3000 && alive() { usleep(100_000); waited += 100 }
    var forced = false
    if flag("--force") && alive() {
        // Still running after the polite request: usually an alert of its own is open
        // ("Unable to expand ..."). Only ever used for an app the task launched.
        for a in runningApps(args[0]) where !a.isTerminated { _ = a.forceTerminate() }
        forced = true
        waited = 0
        while waited < 2000 && alive() { usleep(100_000); waited += 100 }
    }
    emit(["requested": apps.count, "still_running": runningApps(args[0]).filter { !$0.isTerminated }.count, "forced": forced])

case "pdf-info":
    guard args.count >= 1, let doc = PDFDocument(url: URL(fileURLWithPath: args[0])) else { fail("not_found", "pdf") }
    var pages: [[String: Any]] = []
    for i in 0..<doc.pageCount {
        guard let p = doc.page(at: i) else { continue }
        let b = p.bounds(for: .mediaBox)
        pages.append(["rotation": p.rotation, "w": Double(b.width), "h": Double(b.height),
                      "text": String((p.string ?? "").prefix(4000))])
    }
    emit(["pages": pages])

case "img-info":
    guard args.count >= 1, let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[0]) as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else { fail("not_found", "image") }
    let n = Int(opt("--grid") ?? "3") ?? 3
    let w = img.width, h = img.height
    var buf = [UInt8](repeating: 0, count: w * h * 4)
    let ctx = CGContext(data: &buf, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                        space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
    var samples: [[String: Any]] = []
    for gy in 0..<n {
        for gx in 0..<n {
            let fx = n == 1 ? 0.5 : 0.1 + 0.8 * Double(gx) / Double(n - 1)
            let fy = n == 1 ? 0.5 : 0.1 + 0.8 * Double(gy) / Double(n - 1)
            let x = min(w - 1, Int(fx * Double(w))), y = min(h - 1, Int(fy * Double(h)))
            let o = (y * w + x) * 4
            samples.append(["fx": fx, "fy": fy, "r": Int(buf[o]), "g": Int(buf[o + 1]), "b": Int(buf[o + 2]), "a": Int(buf[o + 3])])
        }
    }
    var exif: [String: Any] = [:]
    if let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [String: Any],
       let e = props[kCGImagePropertyExifDictionary as String] as? [String: Any] {
        exif["DateTimeOriginal"] = e[kCGImagePropertyExifDateTimeOriginal as String] ?? ""
    }
    emit(["w": w, "h": h, "samples": samples, "exif": exif])

case "make-photo":
    guard args.count >= 1 else { fail("bad_request", "make-photo <out.jpg> --date ...") }
    let out = URL(fileURLWithPath: args[0])
    let dims = (opt("--size") ?? "640x480").split(separator: "x").compactMap { Int($0) }
    let rgb = (opt("--rgb") ?? "90,140,200").split(separator: ",").compactMap { Double($0) }
    let w = dims.count == 2 ? dims[0] : 640, h = dims.count == 2 ? dims[1] : 480
    let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    ctx.setFillColor(red: rgb[0] / 255, green: rgb[1] / 255, blue: rgb[2] / 255, alpha: 1)
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
    ctx.setFillColor(red: 1, green: 1, blue: 1, alpha: 0.8)
    ctx.fill(CGRect(x: w / 4, y: h / 4, width: w / 2, height: h / 8))
    guard let img = ctx.makeImage(),
          let dest = CGImageDestinationCreateWithURL(out as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else { fail("io", "jpeg") }
    let date = opt("--date") ?? "2026:01:01 12:00:00"
    let props: [String: Any] = [kCGImagePropertyExifDictionary as String: [kCGImagePropertyExifDateTimeOriginal as String: date,
                                                                          kCGImagePropertyExifDateTimeDigitized as String: date],
                                kCGImageDestinationLossyCompressionQuality as String: 0.8]
    CGImageDestinationAddImage(dest, img, props as CFDictionary)
    guard CGImageDestinationFinalize(dest) else { fail("io", "finalize") }
    emit(["ok": true, "path": out.path])

case "post":
    guard CGPreflightPostEventAccess() else { fail("not_permitted", "post events") }
    guard args.count >= 1 else { fail("bad_request", "post <click|type|scroll|move> ...") }
    let src = CGEventSource(stateID: .hidSystemState)
    let sub = args[0]
    func pt(_ i: Int) -> CGPoint { CGPoint(x: Double(args[i]) ?? 0, y: Double(args[i + 1]) ?? 0) }
    let t0 = now()
    switch sub {
    case "nudge":
        // Zero-length pointer move: a synthetic event the tracer must see, with no visible effect.
        let here = CGEvent(source: nil)?.location ?? .zero
        CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: here, mouseButton: .left)?.post(tap: .cghidEventTap)
    case "move":
        // A short human-like sweep so the move lasts ~250 ms.
        let to = pt(1)
        let from = CGEvent(source: nil)?.location ?? to
        for i in 1...15 {
            let f = Double(i) / 15
            let p = CGPoint(x: from.x + (to.x - from.x) * f, y: from.y + (to.y - from.y) * f)
            CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
            usleep(16_000)
        }
    case "click":
        let p = pt(1)
        CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
        usleep(40_000)
        CGEvent(mouseEventSource: src, mouseType: .leftMouseDown, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
        usleep(60_000)
        CGEvent(mouseEventSource: src, mouseType: .leftMouseUp, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
    case "type":
        let text = args.count > 1 ? args[1] : ""
        for ch in text.utf16 {
            var c = ch
            for down in [true, false] {
                let e = CGEvent(keyboardEventSource: src, virtualKey: 0, keyDown: down)
                e?.keyboardSetUnicodeString(stringLength: 1, unicodeString: &c)
                e?.post(tap: .cghidEventTap)
                usleep(35_000)
            }
        }
    case "scroll":
        let p = pt(1)
        CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
        let dy = args.count > 3 ? Int(args[3]) ?? 0 : 0
        for _ in 0..<max(1, abs(dy) / 3) {
            CGEvent(scrollWheelEvent2Source: src, units: .line, wheelCount: 1, wheel1: Int32(dy > 0 ? -3 : 3), wheel2: 0, wheel3: 0)?.post(tap: .cghidEventTap)
            usleep(16_000)
        }
    default:
        fail("bad_request", "unknown post kind")
    }
    emit(["ok": true, "start": t0, "end": now()])

case "watch":
    traceMoves = flag("--moves")
    Watcher.shared.start(screen: flag("--screen"))
    if flag("--trace") { _ = startTrace() }
    FileHandle.standardInput.readabilityHandler = { h in
        if h.availableData.isEmpty { exit(0) }
    }
    RunLoop.main.run()

default:
    fail("bad_request", "unknown command \(cmd)")
}
