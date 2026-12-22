import Foundation
import AppKit
import ApplicationServices

final class Router {
    static let shared = Router()
    /// Requests from one client run in order on that client's serial queue.
    /// A few never wait: urgent or read-only methods run inline on the reader
    /// thread, and the blocking review card runs detached.
    private let lock = NSLock()
    private var queues: [Int: DispatchQueue] = [:]
    static let inline: Set<String> = ["stop", "state", "hello", "overlay.decide", "speak_stop", "trace.start", "trace.stop"]
    static let detached: Set<String> = ["overlay.review"]

    private func queue(for sink: Sink) -> DispatchQueue {
        lock.lock(); defer { lock.unlock() }
        if let q = queues[sink.id] { return q }
        let q = DispatchQueue(label: "deskd.client.\(sink.id)", qos: .userInitiated)
        queues[sink.id] = q
        return q
    }

    func forget(_ sink: Sink) {
        lock.lock(); queues[sink.id] = nil; lock.unlock()
        AXRegistry.shared.forget(client: sink.id)
    }

    /// The client whose request is running on this thread (element ids are
    /// kept per client).
    static func currentClient() -> Int {
        (Thread.current.threadDictionary["deskd.client"] as? Int) ?? 0
    }

    private func run(_ method: String, _ params: Params, id: Any, sink: Sink) {
        Thread.current.threadDictionary["deskd.client"] = sink.id
        do {
            // `apps` answers a bare array, as PROTOCOL.md shows.
            if method == "apps" {
                Hub.shared.respond(sink, id: id, result: Apps.list())
                return
            }
            let r = try dispatch(method, params)
            Hub.shared.respond(sink, id: id, result: r)
        } catch let e as WireError {
            Hub.shared.respondError(sink, id: id, e)
        } catch {
            Hub.shared.respondError(sink, id: id, WireError("internal", "\(error)"))
        }
    }

    func handleLine(_ line: Data, sink: Sink) {
        guard let obj = try? JSONSerialization.jsonObject(with: line, options: []), let req = obj as? JSON else {
            Hub.shared.respondError(sink, id: NSNull(), badRequest("line is not a JSON object"))
            return
        }
        let id: Any
        if let s = req["id"] as? String { id = s }
        else if let n = req["id"] as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() { id = n }
        else {
            Hub.shared.respondError(sink, id: NSNull(), badRequest("'id' must be an integer or string"))
            return
        }
        guard let method = req["method"] as? String else {
            Hub.shared.respondError(sink, id: id, badRequest("missing 'method'"))
            return
        }
        if let p = req["params"], !(p is NSNull), !(p is JSON) {
            Hub.shared.respondError(sink, id: id, badRequest("'params' must be an object"))
            return
        }
        let params = Params(req["params"])
        if Router.inline.contains(method) {
            run(method, params, id: id, sink: sink)
        } else if Router.detached.contains(method) {
            Thread.detachNewThread { self.run(method, params, id: id, sink: sink) }
        } else {
            queue(for: sink).async { self.run(method, params, id: id, sink: sink) }
        }
    }

    static func perm(_ b: Bool) -> String { b ? "granted" : "unknown" }

    func dispatch(_ method: String, _ p: Params) throws -> JSON {
        switch method {
        // Session
        case "hello":
            return [
                "version": deskdVersion,
                "pid": Int(getpid()),
                "permissions": [
                    "screen": Router.perm(CGPreflightScreenCaptureAccess()),
                    "accessibility": Router.perm(AXIsProcessTrusted()),
                    "post_events": Router.perm(CGPreflightPostEventAccess()),
                    "listen_events": Router.perm(CGPreflightListenEventAccess()),
                    "microphone": Listener.micStatus(),
                    "speech": Listener.speechStatus(),
                ],
                "displays": Displays.wire(),
                "guard_ms": Int(Safety.shared.guardMs),
                "stop_hotkey": Safety.shared.stopHotkeyDescription,
                "input_monitor": Safety.shared.tapAlive,
            ]
        case "state":
            let s = Safety.shared.snapshot()
            return [
                "idle_ms": Int(s.idleMs),
                "stopped": s.stopped,
                "stop_source": Safety.shared.stopSource ?? NSNull(),
                "secure_input": secureInputEnabled(),
                "speaking": Speaker.shared.speaking,
                "listening": Listener.shared.listening,
                "watching": Watcher.shared.active,
                "review_open": Overlay.reviewIsOpen,
                "system_prompt": SystemPromptMonitor.shared.wire(),
                "frontmost": Apps.frontmost(),
                "pointer": { let c = Acting.currentPointer(); return [c.x, c.y] }(),
            ]
        case "stop":
            Safety.shared.latchStop(source: "api", reason: try? p.string("reason") ?? nil)
            return ["stopped": true]
        case "resume":
            Safety.shared.resume()
            return ["stopped": false]
        case "configure":
            if let g = try p.double("guard_ms") { Safety.shared.setGuardMs(g) }
            return ["guard_ms": Int(Safety.shared.guardMs), "stop_hotkey": Safety.shared.stopHotkeyDescription]

        // Seeing
        case "capture": return try Capturer.shared.capture(p)
        case "watch": return try Watcher.shared.start(p)
        case "unwatch": return Watcher.shared.stop()
        case "wait_settled": return try Capturer.shared.waitSettled(p)
        case "ax_snapshot":
            var r = try AX.snapshot(p)
            // Rule 7: say so when a system prompt is on screen (input is refused).
            r["system_prompt"] = SystemPromptMonitor.shared.wire()
            return r
        case "ax_at":
            guard let r = axBounded(2.5, { Result { try AX.at(p) } }) else {
                throw WireError("timeout", "the app under that point did not answer accessibility queries within 2.5 s")
            }
            return try r.get()
        case "keyboard":
            guard let r = axBounded(1.5, { Result { try AX.keyboard(p) } }) else {
                throw WireError("timeout", "the app did not say what holds the keyboard within 1.5 s")
            }
            return try r.get()
        case "menus": return try Menus.list(p)
        case "apps": return ["apps": Apps.list()]  // only reached internally; run() answers a bare array
        case "window_at":
            // deskd extension: owner of the topmost on-screen window at a point.
            let pt = CGPoint(x: try p.reqDouble("x"), y: try p.reqDouble("y"))
            let top = WindowInfo.ownerPid(at: pt, includeSelf: true)
            let hit = WindowInfo.hitPid(at: pt)
            return ["pid": hit.map { Int($0) } ?? NSNull(), "top_window_pid": top.map { Int($0) } ?? NSNull(),
                    "is_deskd": hit == getpid()]
        case "trace.start": return try Tracer.shared.start(p)
        case "trace.stop": return Tracer.shared.stop()

        // Acting
        case "move": return try Acting.move(p)
        case "click": return try Acting.click(p)
        case "drag": return try Acting.drag(p)
        case "scroll": return try Acting.scroll(p)
        case "key": return try Acting.key(p)
        case "type": return try Acting.type(p)
        case "ax_press": return try AX.press(p)
        case "menu_press": return try Menus.press(p)
        case "ax_set_value": return try AX.setValue(p)
        case "ax_value": return try AX.value(p)
        case "ax_focus": return try AX.focus(p)
        case "ax_select_text": return try AX.selectText(p)
        case "activate": return try Apps.activate(p)
        case "open": return try Apps.open(p)

        // Showing
        case "overlay.status": return try Overlay.status(p)
        case "overlay.caption": return try Overlay.caption(p)
        case "overlay.pointer": return try Overlay.pointer(p)
        case "overlay.highlight": return try Overlay.highlight(p)
        case "overlay.plan": return try Overlay.plan(p)
        case "overlay.note": return try Overlay.note(p)
        case "overlay.review": return try Overlay.review(p)
        case "overlay.decide": return try Overlay.decide(p)
        case "overlay.clear": return Overlay.clear(p)

        // Hearing and speaking
        case "speak": return try Speaker.shared.speak(p)
        case "speak_stop": return Speaker.shared.stop()
        case "listen.start": return try Listener.shared.start(p)
        case "listen.stop": return Listener.shared.stop()
        case "listen.inject": return try Listener.shared.inject(p)

        default:
            throw WireError("bad_request", "unknown method '\(method)'")
        }
    }
}
