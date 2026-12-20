import Foundation
import CoreGraphics

/// Safety rule 7, "No answering the system": watches the on-screen window
/// list for a macOS system prompt (password, permission, security dialog).
/// The decision itself is `SystemPromptPolicy.detect` in Policy.swift; this
/// class only reads the window list, caches the answer for 150 ms so the
/// check before every posted event costs nothing, and emits
/// `system_prompt {present, owner}` when a prompt appears or goes away.
final class SystemPromptMonitor {
    static let shared = SystemPromptMonitor()
    static let cacheMs: Double = 150
    static let pollMs: Int = 400

    private let lock = NSLock()
    private var cachedAt: Double = -1e12
    private var cached: String?
    private var reported: String?        // last owner announced by the event (nil = none)
    private var timer: DispatchSourceTimer?

    /// Owner of the visible system prompt, or nil. At most 150 ms old.
    func current() -> String? {
        let now = monoMs()
        lock.lock()
        if now - cachedAt < SystemPromptMonitor.cacheMs {
            let c = cached
            lock.unlock()
            return c
        }
        lock.unlock()
        return refresh()
    }

    /// `{owner}` for `state` and `ax_snapshot`, or NSNull.
    func wire() -> Any {
        if let o = current() { return ["owner": o] as JSON }
        return NSNull()
    }

    @discardableResult
    func refresh() -> String? {
        let owner = SystemPromptPolicy.detect(SystemPromptMonitor.rows())
        lock.lock()
        cached = owner
        cachedAt = monoMs()
        let changed = owner != reported
        if changed { reported = owner }
        lock.unlock()
        if changed {
            if let o = owner { dlog("system prompt on screen (\(o)); refusing input") } else { dlog("system prompt gone") }
            let f: JSON = ["present": owner != nil, "owner": owner ?? NSNull()]
            eventQueue.async { Hub.shared.emit("system_prompt", f) }
        }
        return owner
    }

    /// Poll so the event fires even when no input method is being called.
    func startPolling() {
        lock.lock()
        defer { lock.unlock() }
        guard timer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "deskd.sysprompt", qos: .utility))
        t.schedule(deadline: .now(), repeating: .milliseconds(SystemPromptMonitor.pollMs), leeway: .milliseconds(100))
        t.setEventHandler { [weak self] in _ = self?.refresh() }
        t.resume()
        timer = t
    }

    /// The on-screen window list as plain values. Window titles are only
    /// used for the SystemUIServer case and are never sent to clients.
    static func rows() -> [WindowRow]? {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil   // fail closed: SystemPromptPolicy.detect(nil)
        }
        var out: [WindowRow] = []
        out.reserveCapacity(list.count)
        for w in list {
            guard let owner = w[kCGWindowOwnerName as String] as? String else { continue }
            var width = 0.0, height = 0.0
            if let bd = w[kCGWindowBounds as String] as? NSDictionary,
               let r = CGRect(dictionaryRepresentation: bd as CFDictionary) {
                width = Double(r.width)
                height = Double(r.height)
            }
            out.append(WindowRow(owner: owner,
                                 name: w[kCGWindowName as String] as? String,
                                 layer: (w[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0,
                                 alpha: (w[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1,
                                 width: width, height: height))
        }
        return out
    }
}
