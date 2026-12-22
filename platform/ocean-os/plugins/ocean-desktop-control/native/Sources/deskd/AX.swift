import Foundation
import AppKit
import ApplicationServices

/// Element ids handed out by `ax_snapshot` / `ax_at`, valid until the next snapshot.
final class AXRegistry {
    static let shared = AXRegistry()
    private let lock = NSLock()
    private struct Space { var gen = 0; var next = 0; var map: [String: AXUIElement] = [:] }
    private var spaces: [Int: Space] = [:]

    /// Ids are per client: one client's snapshot never invalidates another's.
    func newSnapshot(client: Int) -> String {
        lock.lock(); defer { lock.unlock() }
        var sp = spaces[client] ?? Space()
        sp.gen += 1
        sp.next = 0
        sp.map.removeAll(keepingCapacity: true)
        spaces[client] = sp
        return "c\(client)s\(sp.gen)"
    }

    func add(_ el: AXUIElement, client: Int) -> String {
        lock.lock(); defer { lock.unlock() }
        var sp = spaces[client] ?? Space()
        sp.next += 1
        let id = "c\(client)s\(sp.gen)e\(sp.next)"
        sp.map[id] = el
        spaces[client] = sp
        return id
    }

    func get(_ id: String, client: Int) -> AXUIElement? {
        lock.lock(); defer { lock.unlock() }
        return spaces[client]?.map[id]
    }

    func forget(client: Int) {
        lock.lock(); spaces[client] = nil; lock.unlock()
    }
}

/// Runs a blocking accessibility call on its own thread so a hung app can
/// never hold a request (or the client's queue) past `seconds`.
func axBounded<T>(_ seconds: Double, _ body: @escaping () -> T) -> T? {
    let box = BlockingBox<T>()
    let sem = DispatchSemaphore(value: 0)
    let client = Router.currentClient()
    let t = Thread {
        Thread.current.threadDictionary["deskd.client"] = client
        box.result = .success(body())
        sem.signal()
    }
    t.name = "deskd.ax"
    t.start()
    if sem.wait(timeout: .now() + seconds) == .timedOut { return nil }
    return try? box.result?.get()
}

enum AX {
    static let systemWide = AXUIElementCreateSystemWide()
    /// Per-call IPC timeout so a hung app cannot block deskd.
    static let messagingTimeout: Float = 0.35

    static func setup() {
        AXUIElementSetMessagingTimeout(systemWide, messagingTimeout)
    }

    // Many apps build their full accessibility tree only once an assistive
    // client asks for it, the way VoiceOver does: the iWork canvas (table
    // cells, shapes), Chromium and Electron pages. Without the ask a look at
    // such an app shows its toolbar and nothing of its content. Asked once per
    // app, left alone where it is already on, and withdrawn when the helper
    // exits. The set calls can answer with an error and still take effect, so
    // their result is not read.
    private static let fullTreeLock = NSLock()
    private static var fullTreePids: Set<pid_t> = []
    static let fullTreeAttrs = ["AXEnhancedUserInterface", "AXManualAccessibility"]

    /// True when this call asked (the tree may need a moment to appear).
    static func askForFullTree(_ pid: pid_t) -> Bool {
        if pid == getpid() { return false }
        fullTreeLock.lock()
        let seen = fullTreePids.contains(pid)
        if !seen { fullTreePids.insert(pid) }
        fullTreeLock.unlock()
        if seen { return false }
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, messagingTimeout)
        var asked = false
        for name in fullTreeAttrs {
            if let on = attr(app, name) as? Bool, on { continue }      // someone else's: not ours to undo
            _ = AXUIElementSetAttributeValue(app, name as CFString, kCFBooleanTrue)
            asked = true
        }
        if !asked {
            fullTreeLock.lock(); fullTreePids.remove(pid); fullTreeLock.unlock()
        }
        return asked
    }

    static func withdrawFullTrees() {
        fullTreeLock.lock()
        let pids = fullTreePids
        fullTreePids.removeAll()
        fullTreeLock.unlock()
        for pid in pids {
            let app = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(app, 0.2)
            for name in fullTreeAttrs {
                _ = AXUIElementSetAttributeValue(app, name as CFString, kCFBooleanFalse)
            }
        }
    }

    static let attrs: [String] = [
        kAXRoleAttribute, kAXSubroleAttribute, kAXTitleAttribute, kAXValueAttribute,
        kAXDescriptionAttribute, kAXPositionAttribute, kAXSizeAttribute, kAXEnabledAttribute,
        kAXFocusedAttribute, kAXSelectedAttribute, kAXChildrenAttribute, kAXPlaceholderValueAttribute,
        "AXVisibleRows",
    ]
    static let attrsCF = attrs as CFArray

    static let interactiveRoles: Set<String> = [
        "AXButton", "AXCheckBox", "AXRadioButton", "AXTextField", "AXTextArea", "AXComboBox",
        "AXPopUpButton", "AXMenuButton", "AXMenuItem", "AXMenuBarItem", "AXSlider", "AXLink",
        "AXDisclosureTriangle", "AXIncrementor", "AXTab", "AXSearchField", "AXCell", "AXRow",
        "AXSwitch", "AXColorWell", "AXDateField", "AXStepper", "AXSegmentedControl", "AXDockItem",
    ]

    struct Node {
        let el: AXUIElement
        let parentId: String?
        let depth: Int
        var page: CGRect? = nil      // the web page it is part of
    }

    struct Raw {
        var role: String?
        var subrole: String?
        var title: String?
        var value: Any?
        var description: String?
        var placeholder: String?
        var frame: CGRect?
        var enabled: Bool?
        var focused: Bool?
        var selected: Bool?
        var children: [AXUIElement] = []
    }

    static func isAXError(_ v: AnyObject) -> Bool {
        if CFGetTypeID(v) == AXValueGetTypeID() {
            return AXValueGetType(v as! AXValue) == .axError
        }
        return false
    }

    static func read(_ el: AXUIElement) -> Raw? {
        AXUIElementSetMessagingTimeout(el, messagingTimeout)
        var out: CFArray?
        let err = AXUIElementCopyMultipleAttributeValues(el, attrsCF, AXCopyMultipleAttributeOptions(rawValue: 0), &out)
        guard err == .success, let arr = out as? [AnyObject], arr.count == attrs.count else { return nil }
        func v(_ i: Int) -> AnyObject? {
            let x = arr[i]
            if x is NSNull || isAXError(x) { return nil }
            return x
        }
        var r = Raw()
        r.role = v(0) as? String
        r.subrole = v(1) as? String
        r.title = v(2) as? String
        r.value = v(3)
        r.description = v(4) as? String
        var pos = CGPoint.zero, size = CGSize.zero
        var havePos = false, haveSize = false
        if let p = v(5), CFGetTypeID(p) == AXValueGetTypeID() {
            havePos = AXValueGetValue(p as! AXValue, .cgPoint, &pos)
        }
        if let s = v(6), CFGetTypeID(s) == AXValueGetTypeID() {
            haveSize = AXValueGetValue(s as! AXValue, .cgSize, &size)
        }
        if havePos && haveSize { r.frame = CGRect(origin: pos, size: size) }
        r.enabled = (v(7) as? NSNumber)?.boolValue
        r.focused = (v(8) as? NSNumber)?.boolValue
        r.selected = (v(9) as? NSNumber)?.boolValue
        let kids = (v(10) as? [AnyObject]) ?? []
        r.placeholder = v(11) as? String
        let visibleRows = v(12) as? [AnyObject]
        var children: [AXUIElement] = []
        // For tables and outlines walk only the visible rows (plus non-row
        // children such as headers), never all 10k rows.
        if let rows = visibleRows, r.role == "AXTable" || r.role == "AXOutline" {
            for k in kids where CFGetTypeID(k) == AXUIElementGetTypeID() {
                let ke = k as! AXUIElement
                var role: CFTypeRef?
                if AXUIElementCopyAttributeValue(ke, kAXRoleAttribute as CFString, &role) == .success,
                   (role as? String) == "AXRow" { continue }
                children.append(ke)
            }
            for k in rows where CFGetTypeID(k) == AXUIElementGetTypeID() { children.append(k as! AXUIElement) }
        } else {
            for k in kids where CFGetTypeID(k) == AXUIElementGetTypeID() { children.append(k as! AXUIElement) }
        }
        r.children = children
        return r
    }

    static func actions(_ el: AXUIElement) -> [String] {
        AXUIElementSetMessagingTimeout(el, messagingTimeout)
        var names: CFArray?
        guard AXUIElementCopyActionNames(el, &names) == .success, let a = names as? [String] else { return [] }
        return a
    }

    static func valueString(_ v: Any?, secure: Bool) -> Any? {
        if secure { return nil }
        guard let v = v else { return nil }
        if let s = v as? String {
            return s.count > 500 ? String(s.prefix(500)) + "…" : s
        }
        if let n = v as? NSNumber {
            if CFGetTypeID(n) == CFBooleanGetTypeID() { return n.boolValue }
            return n.doubleValue
        }
        if let a = v as? NSAttributedString {
            let s = a.string
            return s.count > 500 ? String(s.prefix(500)) + "…" : s
        }
        if CFGetTypeID(v as AnyObject) == AXValueGetTypeID() {
            let axv = v as! AXValue
            var p = CGPoint.zero, sz = CGSize.zero, rg = CFRange()
            switch AXValueGetType(axv) {
            case .cgPoint: if AXValueGetValue(axv, .cgPoint, &p) { return [p.x, p.y] }
            case .cgSize: if AXValueGetValue(axv, .cgSize, &sz) { return [sz.width, sz.height] }
            case .cfRange: if AXValueGetValue(axv, .cfRange, &rg) { return [rg.location, rg.length] }
            default: break
            }
        }
        return nil
    }

    static func isSecure(_ r: Raw) -> Bool {
        r.subrole == "AXSecureTextField" || r.role == "AXSecureTextField"
    }

    /// Whether a text area's styled runs are worth reading: a text area
    /// with a non-empty string value that is not secure.
    static func wantsStyles(_ r: Raw) -> Bool {
        guard r.role == "AXTextArea", !isSecure(r), let s = r.value as? String else { return false }
        return !s.isEmpty
    }

    /// `styles`: also read the styled runs of a text area (one extra call to
    /// the app; on any failure the element simply has no `styles`).
    static func element(_ id: String, _ el: AXUIElement, parent: String?, raw r: Raw, actions acts: [String],
                        styles: Bool = false) -> JSON {
        var o: JSON = ["id": id, "role": r.role ?? "AXUnknown"]
        if let p = parent { o["parent"] = p } else { o["parent"] = NSNull() }
        if let s = r.subrole { o["subrole"] = s }
        if let t = r.title, !t.isEmpty { o["title"] = t }
        if let v = valueString(r.value, secure: isSecure(r)) {
            if let s = v as? String { if !s.isEmpty { o["value"] = s } } else { o["value"] = v }
        }
        if isSecure(r) { o["secure"] = true }
        if let d = r.description, !d.isEmpty { o["description"] = d }
        if let ph = r.placeholder, !ph.isEmpty { o["placeholder"] = ph }
        if let f = r.frame { o["frame"] = [round1(f.origin.x), round1(f.origin.y), round1(f.size.width), round1(f.size.height)] }
        if let e = r.enabled { o["enabled"] = e }
        if let f = r.focused, f { o["focused"] = true }
        if let f = r.focused, f, !isSecure(r), let role = r.role, role == "AXTextArea" || role == "AXTextField",
           let sel = attr(el, kAXSelectedTextAttribute) as? String, !sel.isEmpty {
            // What is selected in the field with the keyboard: without it a
            // planner cannot tell that its own selection took.
            o["selection"] = sel.count > 200 ? String(sel.prefix(200)) + "\u{2026}" : sel
        }
        if let s = r.selected, s { o["selected"] = true }
        if !acts.isEmpty { o["actions"] = acts }
        if styles, wantsStyles(r), let text = r.value as? String, let st = TextStyles.read(el, text: text) {
            o["styles"] = st.runs
            if st.more { o["styles_more"] = true }
        }
        return o
    }

    static func isInteractive(_ r: Raw, _ acts: [String]) -> Bool {
        if let role = r.role, interactiveRoles.contains(role) { return true }
        return acts.contains { $0 != "AXShowMenu" && $0 != "AXScrollToVisible" && $0 != "AXShowDefaultUI" && $0 != "AXShowAlternateUI" }
    }

    static func pidOf(_ el: AXUIElement) -> pid_t? {
        var pid: pid_t = 0
        return AXUIElementGetPid(el, &pid) == .success ? pid : nil
    }

    static func appInfo(_ pid: pid_t) -> JSON {
        let app = NSRunningApplication(processIdentifier: pid)
        return ["name": app?.localizedName ?? NSNull(), "bundle_id": app?.bundleIdentifier ?? NSNull(), "pid": Int(pid)]
    }

    private static let pathRowRoles: Set<String> = ["AXRow", "AXOutlineRow", "AXCell"]

    /// The file path a Finder item stands for: its own AXURL, or for a row
    /// or cell the AXURL of something directly inside it. `lookups` counts
    /// attribute reads so one snapshot stays bounded.
    static func filePath(of el: AXUIElement, role: String?, lookups: inout Int) -> String? {
        func url(_ e: AXUIElement) -> String? {
            lookups += 1
            guard let v = attr(e, "AXURL") else { return nil }
            if let u = v as? URL { return u.isFileURL ? u.path : nil }
            if let s = v as? String, let u = URL(string: s), u.isFileURL { return u.path }
            return nil
        }
        if let p = url(el) { return p }
        guard let role = role, pathRowRoles.contains(role) else { return nil }
        lookups += 1
        guard let kids = attr(el, kAXChildrenAttribute) as? [AnyObject] else { return nil }
        for k in kids.prefix(4) {
            guard let e = axElement(k) else { continue }
            if let p = url(e) { return p }
            lookups += 1
            if let grand = attr(e, kAXChildrenAttribute) as? [AnyObject] {
                for g in grand.prefix(3) { if let ge = axElement(g), let p = url(ge) { return p } }
            }
        }
        return nil
    }

    /// File paths of the first few items shown in a window (AXURL on Finder's
    /// icons and rows). Bounded: at most 250 elements and 80 ms.
    static func itemPaths(in window: AXUIElement, limit: Int = 12) -> [String] {
        var out: [String] = []
        var queue: [(AXUIElement, Int)] = [(window, 0)]
        var head = 0
        let t0 = monoMs()
        while head < queue.count, head < 250, out.count < limit, monoMs() - t0 < 80 {
            let (el, depth) = queue[head]
            head += 1
            if let v = attr(el, "AXURL") {
                var path: String?
                if let u = v as? URL { path = u.isFileURL ? u.path : nil }
                else if let s = v as? String, let u = URL(string: s), u.isFileURL { path = u.path }
                if let p = path { out.append(p); continue }   // an item: its own children add nothing
            }
            if depth < 8, let kids = attr(el, kAXChildrenAttribute) as? [AnyObject] {
                for k in kids.prefix(40) { if let e = axElement(k) { queue.append((e, depth + 1)) } }
            }
        }
        return out
    }

    /// Finder's path bar, when it is shown: the file paths of its entries from
    /// the top down, and the names Finder shows for them. It is the one list
    /// in the window whose entries walk down a single branch. Bounded: at
    /// most 220 elements and 60 ms.
    static func pathBar(in window: AXUIElement) -> (paths: [String], names: [String]) {
        func url(_ e: AXUIElement) -> String? {
            guard let v = attr(e, "AXURL") else { return nil }
            if let u = v as? URL { return u.isFileURL ? u.path : nil }
            if let s = v as? String, let u = URL(string: s), u.isFileURL { return u.path }
            return nil
        }
        var queue: [(AXUIElement, Int)] = [(window, 0)]
        var head = 0
        let t0 = monoMs()
        while head < queue.count, head < 220, monoMs() - t0 < 60 {
            let (el, depth) = queue[head]
            head += 1
            let kids = (attr(el, kAXChildrenAttribute) as? [AnyObject]) ?? []
            if depth > 0, (attr(el, kAXRoleAttribute) as? String) == "AXList" {
                var paths: [String] = [], names: [String] = []
                for k in kids.prefix(40) {
                    guard let e = axElement(k) else { continue }
                    var hit: (String, AXUIElement)?
                    if let p = url(e) { hit = (p, e) }
                    else if let inner = attr(e, kAXChildrenAttribute) as? [AnyObject] {
                        for g in inner.prefix(4) { if let ge = axElement(g), let p = url(ge) { hit = (p, ge); break } }
                    }
                    if let (p, e2) = hit {
                        paths.append(p)
                        names.append((attr(e2, kAXValueAttribute) as? String) ?? (attr(e2, kAXTitleAttribute) as? String) ?? "")
                    }
                }
                if FolderPolicy.isChain(paths) { return (paths, names) }
                continue
            }
            if depth < 6 { for k in kids.prefix(24) { if let e = axElement(k) { queue.append((e, depth + 1)) } } }
        }
        return ([], [])
    }

    static func attr(_ el: AXUIElement, _ name: String) -> AnyObject? {
        AXUIElementSetMessagingTimeout(el, messagingTimeout)
        var v: CFTypeRef?
        guard AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success, let x = v else { return nil }
        return x as AnyObject
    }

    static func axElement(_ o: AnyObject?) -> AXUIElement? {
        guard let o = o, CFGetTypeID(o) == AXUIElementGetTypeID() else { return nil }
        return (o as! AXUIElement)
    }

    // MARK: snapshot

    /// Partial results shared between a snapshot walker and its caller.
    final class Walk {
        let lock = NSLock()
        var elements: [JSON] = []
        var windowInfo: JSON = [:]
        var truncated = false
        var error: WireError?
        var abandoned = false
        var unresponsive = false
        var hidden: [String: Int] = [:]      // items of a web page scrolled out of view, by side
        var lastPhase = "start"
        /// The window's frame, once read.
        var windowFrame: CGRect? {
            lock.lock(); defer { lock.unlock() }
            guard let f = windowInfo["frame"] as? [CGFloat], f.count == 4 else { return nil }
            return CGRect(x: f[0], y: f[1], width: f[2], height: f[3])
        }
        func isAbandoned() -> Bool { lock.lock(); defer { lock.unlock() }; return abandoned }
    }

    private static let stuckLock = NSLock()
    private static var stuckPids: [pid_t: Double] = [:]   // pid -> since (mono ms)

    /// The app that has the keyboard when it is not the one in front and it
    /// shows a window: a panel drawn over the frontmost app.
    /// The app a person would say is in front (see FocusPolicy.menuOwnerIsInFront).
    static func frontApp() -> NSRunningApplication? {
        guard let f = onMain({ NSWorkspace.shared.frontmostApplication }) else { return nil }
        let regular = onMain { f.activationPolicy == .regular }
        if regular { return f }
        guard let m = onMain({ NSWorkspace.shared.menuBarOwningApplication }) else { return f }
        let mRegular = onMain { m.activationPolicy == .regular }
        var hasWindow = true     // when accessibility cannot say, the reported app stands
        if AXIsProcessTrusted() {
            let el = AXUIElementCreateApplication(f.processIdentifier)
            AXUIElementSetMessagingTimeout(el, messagingTimeout)
            let wins = attr(el, kAXWindowsAttribute) as? [AnyObject]
            hasWindow = !(wins ?? []).isEmpty || axElement(attr(el, kAXFocusedWindowAttribute)) != nil
        }
        return FocusPolicy.menuOwnerIsInFront(frontIsRegular: regular, frontHasWindow: hasWindow, front: Int(f.processIdentifier),
                                             menuOwner: Int(m.processIdentifier), menuOwnerIsRegular: mRegular) ? m : f
    }

    static func keyboardPanelPid(front: pid_t) -> pid_t? {
        guard let fa = axElement(attr(systemWide, kAXFocusedApplicationAttribute)) else { return nil }
        var pid: pid_t = 0
        guard AXUIElementGetPid(fa, &pid) == .success else { return nil }
        if pid == front || pid == getpid() { return nil }
        AXUIElementSetMessagingTimeout(fa, messagingTimeout)
        let hasWindow = axElement(attr(fa, kAXFocusedWindowAttribute)) != nil
        return FocusPolicy.looksAtKeyboardApp(front: Int(front), keyboard: Int(pid), own: Int(getpid()), hasWindow: hasWindow) ? pid : nil
    }

    static func snapshot(_ p: Params) throws -> JSON {
        guard AXIsProcessTrusted() else { throw WireError("not_permitted", "Accessibility permission not granted") }
        let scope = try p.oneOf("scope", ["focused_window", "frontmost_app", "menu_bar", "all"], default: "focused_window") ?? "focused_window"
        let maxNodes = min(5000, max(1, try p.int("max_nodes") ?? 400))
        let maxDepth = min(100, max(1, try p.int("max_depth") ?? 30))
        let interactiveOnly = try p.bool("interactive_only") ?? false
        let budgetMs = min(8000, max(200, try p.double("budget_ms") ?? 2500))
        let t0 = monoMs()
        var appPid: pid_t
        var behind: JSON? = nil
        if let pidParam = try p.int("pid") {
            appPid = pid_t(pidParam)
        } else {
            guard let front = frontApp() else {
                throw WireError("not_found", "no frontmost application")
            }
            appPid = front.processIdentifier
            // A panel such as Spotlight takes the keyboard without becoming
            // the frontmost app. What matters to whoever acts next is the
            // panel, so that is what a look with no `pid` shows.
            if FocusPolicy.addsKeyboardField(scope: scope), let kb = keyboardPanelPid(front: appPid) {
                behind = appInfo(appPid)
                appPid = kb
            }
        }
        let client = Router.currentClient()
        let snapId = AXRegistry.shared.newSnapshot(client: client)
        var res: JSON = ["snapshot_id": snapId, "app": appInfo(appPid)]
        if let b = behind { res["behind"] = b }

        // An earlier walk of this app is still blocked inside an AX call:
        // answer at once instead of stacking another blocked thread.
        stuckLock.lock()
        let stuckSince = stuckPids[appPid]
        stuckLock.unlock()
        if let since = stuckSince {
            res["window"] = NSNull()
            res["elements"] = [JSON]()
            res["truncated"] = true
            res["timed_out"] = true
            res["blocked_ms"] = Int(monoMs() - since)
            res["ms"] = round1(monoMs() - t0)
            return res
        }

        if scope != "menu_bar", (try p.bool("full_tree") ?? true), askForFullTree(appPid) {
            res["full_tree_asked"] = true
            usleep(250_000)     // the app builds the tree after the ask; the next look has all of it
        }
        let w = Walk()
        let done = DispatchSemaphore(value: 0)
        let th = Thread {
            walk(w, scope: scope, appPid: appPid, client: client, maxNodes: maxNodes, maxDepth: maxDepth,
                 interactiveOnly: interactiveOnly, t0: t0, budgetMs: budgetMs)
            stuckLock.lock(); stuckPids[appPid] = nil; stuckLock.unlock()
            done.signal()
        }
        th.name = "deskd.ax.walk"
        th.start()
        let finished = done.wait(timeout: .now() + (budgetMs + 250) / 1000) == .success
        w.lock.lock()
        if !finished {
            w.abandoned = true
            stuckLock.lock(); stuckPids[appPid] = monoMs(); stuckLock.unlock()
            dlog("ax_snapshot of pid \(appPid) still blocked in \(w.lastPhase) after \(Int(budgetMs)) ms; returning partial")
        }
        let err = w.error
        let elements = w.elements
        let windowInfo = w.windowInfo
        let truncated = w.truncated || !finished
        let phase = w.lastPhase
        let unresponsive = w.unresponsive
        let hidden = w.hidden
        w.lock.unlock()
        if let e = err, elements.isEmpty { throw e }
        res["window"] = windowInfo.isEmpty ? NSNull() : windowInfo
        res["elements"] = elements
        res["truncated"] = truncated
        if !hidden.isEmpty { res["scrolled_out"] = hidden }
        res["ms"] = round1(monoMs() - t0)
        if unresponsive {
            res["timed_out"] = true
            res["unresponsive"] = true
        }
        if !finished {
            res["timed_out"] = true
            res["blocked_in"] = phase
        } else if truncated && monoMs() - t0 >= budgetMs {
            res["timed_out"] = true
        }
        return res
    }

    private static func walk(_ w: Walk, scope: String, appPid: pid_t, client: Int, maxNodes: Int, maxDepth: Int,
                             interactiveOnly: Bool, t0: Double, budgetMs: Double) {
        func phase(_ s: String) { w.lock.lock(); w.lastPhase = s; w.lock.unlock() }
        func fail(_ e: WireError) { w.lock.lock(); w.error = e; w.lock.unlock() }
        let appEl = AXUIElementCreateApplication(appPid)
        AXUIElementSetMessagingTimeout(appEl, messagingTimeout)
        var roots: [AXUIElement] = []
        phase("roots")
        switch scope {
        case "frontmost_app":
            roots = [appEl]
        case "menu_bar":
            guard let mb = axElement(attr(appEl, kAXMenuBarAttribute)) else { return fail(WireError("not_found", "app has no menu bar")) }
            roots = [mb]
        case "all":
            let apps = onMain { NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular && !$0.isHidden } }
            let ordered = [appPid] + apps.map { $0.processIdentifier }.filter { $0 != appPid }
            for pid in ordered {
                let a = AXUIElementCreateApplication(pid)
                AXUIElementSetMessagingTimeout(a, messagingTimeout)
                roots.append(a)
            }
        default:
            var win = axElement(attr(appEl, kAXFocusedWindowAttribute)) ?? axElement(attr(appEl, kAXMainWindowAttribute))
            // An app in the background may name no focused window, or (Finder)
            // name its desktop. A real window in its list comes first then.
            // A sheet or dialog in front is left as it is: it is what to read.
            let isRealWindow: (AXUIElement?) -> Bool = { e in e != nil && (attr(e!, kAXRoleAttribute) as? String) == "AXWindow" }
            let focusedRole = win == nil ? nil : (attr(win!, kAXRoleAttribute) as? String)
            if WindowPolicy.passOver(focusedRole: focusedRole, hasFocused: win != nil),
               let ws = attr(appEl, kAXWindowsAttribute) as? [AnyObject] {
                if let real = ws.lazy.compactMap({ axElement($0) }).first(where: { isRealWindow($0) }) { win = real }
                else if win == nil, let first = ws.first { win = axElement(first) }
            }
            guard let wnd = win else {
                var role: CFTypeRef?
                let err = AXUIElementCopyAttributeValue(appEl, kAXRoleAttribute as CFString, &role)
                if err == .cannotComplete {
                    // The app is not answering (busy main thread, a modal
                    // panel service): an empty, truncated answer, not an error.
                    w.lock.lock(); w.unresponsive = true; w.truncated = true; w.lock.unlock()
                    return
                }
                return fail(WireError("not_found", "the app has no window"))
            }
            roots = [wnd]
            if let r = read(wnd) {
                var info: JSON = ["title": r.title ?? NSNull()]
                if let f = r.frame { info["frame"] = [f.origin.x, f.origin.y, f.size.width, f.size.height] } else { info["frame"] = NSNull() }
                // Where the window's document or folder lives, when the app says (AXDocument is a file URL).
                if let doc = attr(wnd, "AXDocument") as? String, let u = URL(string: doc), u.isFileURL {
                    info["document"] = u.path
                } else if NSRunningApplication(processIdentifier: appPid)?.bundleIdentifier == "com.apple.finder" {
                    // A Finder window does not say where it is. Its path bar
                    // does when it is shown (an empty folder has nothing
                    // else to go by); otherwise the folder its items share.
                    let bar = pathBar(in: wnd)
                    var lastIsFolder: ObjCBool = true
                    if let last = bar.paths.last { _ = FileManager.default.fileExists(atPath: last, isDirectory: &lastIsFolder) }
                    if let folder = FolderPolicy.folder(pathBar: bar.paths, names: bar.names, title: r.title,
                                                        lastIsFolder: lastIsFolder.boolValue, items: itemPaths(in: wnd)) {
                        info["document"] = folder
                        info["document_source"] = bar.paths.isEmpty ? "items" : "path_bar"
                    }
                }
                w.lock.lock(); w.windowInfo = info; w.lock.unlock()
            }
        }
        let screens = Screens.bounds()
        var visited = 0
        // Finder's items say which file they are (AXURL); the pilot rates
        // opening one by what it really is, not by the name shown.
        let isFinder = NSRunningApplication(processIdentifier: appPid)?.bundleIdentifier == "com.apple.finder"
        var pathLookups = 0
        // Styled runs cost one more call per text area: at most a few per
        // look, and only while the budget has room for a slow answer.
        var styleReads = 0
        func roomForStyles(_ r: Raw) -> Bool {
            guard wantsStyles(r), styleReads < 4, budgetMs - (monoMs() - t0) > 500 else { return false }
            styleReads += 1
            return true
        }
        // Breadth-first so top-level structure survives the node cap.
        var queue: [Node] = roots.map { Node(el: $0, parentId: nil, depth: 0) }
        var head = 0
        var count = 0
        var truncated = false
        defer { w.lock.lock(); w.truncated = w.truncated || truncated || head < queue.count; w.lock.unlock() }
        // Where the keyboard is. An app can edit in place in a field that is
        // not among its window's children (Finder renaming an item does):
        // the walk then shows no focused element at all and a caller cannot
        // tell that typing would land in a text field. That field is added.
        // (Finder also marks many of its cells focused; only a text field counts.)
        var sawFocus = false
        var textEls: [(el: AXUIElement, at: Int)] = []   // text fields the walk emitted, by place in w.elements
        defer {
            if !sawFocus, FocusPolicy.addsKeyboardField(scope: scope), !w.isAbandoned(),
               let fv = attr(appEl, kAXFocusedUIElementAttribute), CFGetTypeID(fv) == AXUIElementGetTypeID() {
                let fel = fv as! AXUIElement
                if let known = textEls.first(where: { CFEqual($0.el, fel) }) {
                    // the walk has it but the field did not say it was focused
                    w.lock.lock()
                    if !w.abandoned, known.at < w.elements.count { w.elements[known.at]["focused"] = true }
                    w.lock.unlock()
                } else if let r = read(fel), FocusPolicy.isTextRole(r.role), let f = r.frame, f.width >= 1, f.height >= 1,
                          screens.contains(where: { $0.intersects(f) }) {
                    let id = AXRegistry.shared.add(fel, client: client)
                    var e = element(id, fel, parent: nil, raw: r, actions: actions(fel), styles: roomForStyles(r))
                    e["focused"] = true
                    e["keyboard_field"] = true   // found by asking the app, not by walking the window
                    w.lock.lock()
                    if !w.abandoned { w.elements.append(e) }
                    w.lock.unlock()
                }
            }
        }
        while head < queue.count {
            if w.isAbandoned() { truncated = true; return }
            if count >= maxNodes { truncated = true; return }
            if monoMs() - t0 > budgetMs { truncated = true; return }
            let n = queue[head]
            head += 1
            visited += 1
            if visited > maxNodes * 20 { truncated = true; return }
            phase("read node \(visited)")
            guard let r = read(n.el) else { continue }
            var emitId: String? = nil
            var skipChildren = false
            let zeroOrNone = r.frame.map { $0.width < 1 || $0.height < 1 } ?? true
            let offscreen = r.frame.map { f in !screens.contains { $0.intersects(f) } } ?? false
            if offscreen && !zeroOrNone { skipChildren = true }
            if let page = n.page, let f = r.frame, r.focused != true, let side = ScrollPolicy.hidden(f, in: page) {
                w.lock.lock(); w.hidden[side, default: 0] += 1; w.lock.unlock()
                continue
            }
            let page = r.role == "AXWebArea" ? r.frame.map { f in w.windowFrame.map { f.intersection($0) } ?? f } : n.page
            let isRoot = n.depth == 0
            if (!zeroOrNone && !offscreen) || isRoot {
                phase("actions of node \(visited)")
                let acts = actions(n.el)
                if !interactiveOnly || isInteractive(r, acts) || isRoot {
                    let id = AXRegistry.shared.add(n.el, client: client)
                    var e = element(id, n.el, parent: n.parentId, raw: r, actions: acts, styles: roomForStyles(r))
                    if isFinder, pathLookups < 300, let p = filePath(of: n.el, role: r.role, lookups: &pathLookups) {
                        e["path"] = p   // the file or folder this Finder item stands for
                    }
                    w.lock.lock()
                    let place = w.elements.count
                    if !w.abandoned { w.elements.append(e) }
                    w.lock.unlock()
                    if FocusPolicy.isTextRole(r.role) {
                        if r.focused == true { sawFocus = true }
                        textEls.append((el: n.el, at: place))
                    }
                    count += 1
                    emitId = id
                }
            }
            if !skipChildren && n.depth + 1 <= maxDepth {
                let pid = emitId ?? n.parentId
                for c in r.children { queue.append(Node(el: c, parentId: pid, depth: n.depth + 1, page: page)) }
            } else if !skipChildren && !r.children.isEmpty {
                truncated = true
            }
        }
    }

    static func at(_ p: Params) throws -> JSON {
        guard AXIsProcessTrusted() else { throw WireError("not_permitted", "Accessibility permission not granted") }
        let x = try p.reqDouble("x"), y = try p.reqDouble("y")
        var hit: AXUIElement?
        let err = AXUIElementCopyElementAtPosition(systemWide, Float(x), Float(y), &hit)
        if err == .cannotComplete || err == .failure {
            // The app under the point did not answer: unknown, which is not the same as empty.
            throw WireError("timeout", "the app at (\(Int(x)), \(Int(y))) did not answer")
        }
        guard err == .success, var el = hit else { throw WireError("not_found", "no element at (\(Int(x)), \(Int(y)))") }
        if pidOf(el) == getpid() {
            throw WireError("not_found", "only deskd's overlay is at that point")
        }
        var chain: [AXUIElement] = [el]
        var guardCount = 0
        while let parent = axElement(attr(el, kAXParentAttribute)), guardCount < 60 {
            chain.append(parent)
            el = parent
            guardCount += 1
        }
        chain.reverse()  // root (application) first, hit element last
        var elements: [JSON] = []
        var parentId: String? = nil
        var windowInfo: JSON = [:]
        for e in chain {
            guard let r = read(e) else { continue }
            let id = AXRegistry.shared.add(e, client: Router.currentClient())
            elements.append(element(id, e, parent: parentId, raw: r, actions: actions(e), styles: wantsStyles(r)))
            if r.role == "AXWindow", let f = r.frame {
                windowInfo = ["title": r.title ?? NSNull(), "frame": [f.origin.x, f.origin.y, f.size.width, f.size.height]]
            }
            parentId = id
        }
        let pid = chain.last.flatMap(pidOf) ?? 0
        return [
            "app": appInfo(pid),
            "window": windowInfo.isEmpty ? NSNull() : windowInfo,
            "elements": elements,
            "target": parentId ?? NSNull(),
            "truncated": false,
        ]
    }

    // MARK: acting on elements (through the gate)

    static func lookup(_ p: Params) throws -> AXUIElement {
        let id = try p.reqString("id")
        guard let el = AXRegistry.shared.get(id, client: Router.currentClient()) else {
            throw WireError("not_found", "element '\(id)' is not in this client's current snapshot")
        }
        return el
    }

    static func press(_ p: Params) throws -> JSON {
        let el = try lookup(p)
        let action = try p.string("action") ?? (kAXPressAction as String)
        guard action.hasPrefix("AX"), action.count < 64 else { throw badRequest("action must be an AX action name") }
        return try InputGate.shared.run(.ax) { ctx in
            try InputGate.shared.checkpoint(ctx)
            var probe: CFTypeRef?
            let alive = AXUIElementCopyAttributeValue(el, kAXRoleAttribute as CFString, &probe) == .success
            let err = AXUIElementPerformAction(el, action as CFString)
            if err != .success, alive, err == .invalidUIElement || err == .cannotComplete {
                // A button that closes its own window, sheet or popover is gone before the press
                // returns, and the press is then reported as failed although it ran. Live, a
                // close button was reported "not found" while its window had in fact closed.
                var after: CFTypeRef?
                if AXUIElementCopyAttributeValue(el, kAXRoleAttribute as CFString, &after) == .invalidUIElement {
                    return ["gone": true]
                }
            }
            guard err == .success else { throw WireError(err == .actionUnsupported ? "bad_request" : "not_found", "AX action \(action) failed (\(err.rawValue))") }
            return [:]
        }
    }

    /// The number a control holds, its range when the app gives one, and whether it can be set.
    static func numberInfo(_ el: AXUIElement) -> JSON {
        var out: JSON = [:]
        if let n = attr(el, kAXValueAttribute) as? NSNumber { out["value"] = n.doubleValue }
        if let n = attr(el, kAXMinValueAttribute) as? NSNumber { out["min"] = n.doubleValue }
        if let n = attr(el, kAXMaxValueAttribute) as? NSNumber { out["max"] = n.doubleValue }
        var settable: DarwinBoolean = false
        if AXUIElementIsAttributeSettable(el, kAXValueAttribute as CFString, &settable) == .success {
            out["settable"] = settable.boolValue
        }
        return out
    }

    static func value(_ p: Params) throws -> JSON { numberInfo(try lookup(p)) }

    static func setValue(_ p: Params) throws -> JSON {
        let el = try lookup(p)
        guard let raw = p.raw["value"], !(raw is NSNull) else { throw badRequest("missing 'value'") }
        if let s = raw as? String, s.count > 2000 { throw badRequest("value refuses more than 2000 characters") }
        if let r = read(el), isSecure(r) { throw WireError("secure_input", "refusing to set a secure text field") }
        if let n = raw as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() {
            // A slider or a stepper holds a number. It is set as one and read back, with its range, so a
            // caller knows whether the control moved: some apps answer success and keep what they had.
            let want = n.doubleValue
            return try InputGate.shared.run(.axValue) { ctx in
                try InputGate.shared.checkpoint(ctx)
                var info = numberInfo(el)
                if (info["settable"] as? Bool) == false { info["applied"] = false; return info }
                guard AXUIElementSetAttributeValue(el, kAXValueAttribute as CFString, n) == .success else {
                    info["applied"] = false; return info
                }
                usleep(40_000)
                info = numberInfo(el)
                if let now = info["value"] as? Double {
                    let span = ((info["max"] as? Double) ?? 0) - ((info["min"] as? Double) ?? 0)
                    info["applied"] = abs(now - want) <= (span > 0 ? span * 0.02 : max(0.01, abs(want) * 0.02))
                } else {
                    info["applied"] = false
                }
                return info
            }
        }
        let cfv: CFTypeRef
        if let s = raw as? String { cfv = s as CFString }
        else if let n = raw as? NSNumber { cfv = n }
        else { throw badRequest("value must be a string, number or boolean") }
        return try InputGate.shared.run(.axValue) { ctx in
            try InputGate.shared.checkpoint(ctx)
            let err = AXUIElementSetAttributeValue(el, kAXValueAttribute as CFString, cfv)
            guard err == .success else { throw WireError("bad_request", "setting AXValue failed (\(err.rawValue))") }
            // An app can accept the value and keep what it had (a spreadsheet's cell
            // editor does). Read it back, so a caller never believes text is there
            // that is not. Left out when the element's text cannot be read.
            guard let want = raw as? String else { return [:] }
            var applied: Bool? = nil
            for i in 0..<4 {
                guard let now = attr(el, kAXValueAttribute) as? String else { break }
                applied = (now == want)
                if now == want { break }
                if i < 3 { usleep(15_000) }
            }
            if let a = applied { return ["applied": a] }
            return [:]
        }
    }

    static func focus(_ p: Params) throws -> JSON {
        let el = try lookup(p)
        return try InputGate.shared.run(.ax) { ctx in
            try InputGate.shared.checkpoint(ctx)
            let err = AXUIElementSetAttributeValue(el, kAXFocusedAttribute as CFString, kCFBooleanTrue)
            guard err == .success else { throw WireError("bad_request", "setting AXFocused failed (\(err.rawValue))") }
            // An app can accept the attribute and leave the keyboard where it
            // was (toolbar fields do). Read it back, so a caller never sends
            // keys believing they will land here.
            var focused = false
            for i in 0..<6 {
                if hasKeyboard(el) { focused = true; break }
                if i < 5 { usleep(15_000) }
            }
            return ["focused": focused]
        }
    }

    /// Select a stretch of text in a text field or text area by naming it.
    /// The search runs here, over the element's whole value, so a caller
    /// never needs more of the text than a snapshot already shows. Selects
    /// nothing unless the text is there exactly once (or `occurrence` says
    /// which), and reads the selection back.
    static func selectText(_ p: Params) throws -> JSON {
        let el = try lookup(p)
        guard let want = try p.string("text"), !want.isEmpty, want.count <= 500 else {
            throw badRequest("'text' must be 1 to 500 characters")
        }
        if let r = read(el), isSecure(r) { throw WireError("secure_input", "refusing to read a secure text field") }
        guard let full = attr(el, kAXValueAttribute) as? String else {
            throw WireError("bad_request", "that element has no text to select in")
        }
        let ranges = TextFind.ranges(of: want, in: full)
        guard !ranges.isEmpty else { throw WireError("no_match", "that text is not in the field") }
        let occ = try p.int("occurrence")
        if ranges.count > 1 && occ == nil {
            throw WireError("ambiguous", "that text is there \(ranges.count) times; give more of the words around it")
        }
        let k = (occ ?? 1) - 1
        guard k >= 0 && k < ranges.count else { throw badRequest("occurrence is out of range (1 to \(ranges.count))") }
        var range = CFRange(location: ranges[k].location, length: ranges[k].length)
        guard let axv = AXValueCreate(.cfRange, &range) else { throw WireError("bad_request", "could not build the range") }
        return try InputGate.shared.run(.ax) { ctx in
            try InputGate.shared.checkpoint(ctx)
            _ = AXUIElementSetAttributeValue(el, kAXFocusedAttribute as CFString, kCFBooleanTrue)
            let err = AXUIElementSetAttributeValue(el, kAXSelectedTextRangeAttribute as CFString, axv)
            guard err == .success else { throw WireError("bad_request", "setting the selection failed (\(err.rawValue))") }
            var took = false
            for i in 0..<6 {
                if let s = attr(el, kAXSelectedTextAttribute) as? String, (s as NSString).length == ranges[k].length { took = true; break }
                if i < 5 { usleep(15_000) }
            }
            return ["selected": took, "matches": ranges.count, "focused": hasKeyboard(el)]
        }
    }

    /// Whether `el` holds the keyboard: its own AXFocused, or the app's
    /// focused element is `el` or a direct child of it (a field's editor).
    static func hasKeyboard(_ el: AXUIElement) -> Bool {
        if let f = attr(el, kAXFocusedAttribute) as? Bool, f { return true }
        var pid: pid_t = 0
        guard AXUIElementGetPid(el, &pid) == .success else { return false }
        let app = AXUIElementCreateApplication(pid)
        guard let fv = attr(app, kAXFocusedUIElementAttribute), CFGetTypeID(fv) == AXUIElementGetTypeID() else { return false }
        let f = fv as! AXUIElement
        if CFEqual(f, el) { return true }
        if let pv = attr(f, kAXParentAttribute), CFGetTypeID(pv) == AXUIElementGetTypeID(), CFEqual(pv as! AXUIElement, el) { return true }
        return false
    }

    /// What holds the keyboard in an app (`pid`, else the frontmost one): the
    /// focused element's role and frame, and whether text is typed there. An
    /// app can put its own editor over a field when the field is clicked (a
    /// form field in a PDF, a spreadsheet cell being edited): the element that
    /// was clicked never reports focus, and this says where keys will land.
    /// Reads only.
    static func keyboard(_ p: Params) throws -> JSON {
        var pid = pid_t(try p.int("pid") ?? 0)
        if pid == 0 { pid = frontApp()?.processIdentifier ?? 0 }
        guard pid != 0 else { return [:] }
        var out: JSON = ["pid": Int(pid)]
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, messagingTimeout)
        guard let fv = attr(app, kAXFocusedUIElementAttribute), CFGetTypeID(fv) == AXUIElementGetTypeID(),
              let r = read(fv as! AXUIElement) else { return out }
        if let role = r.role { out["role"] = role }
        if let sub = r.subrole { out["subrole"] = sub }
        if let f = r.frame { out["frame"] = [round1(f.origin.x), round1(f.origin.y), round1(f.size.width), round1(f.size.height)] }
        out["text"] = ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"].contains(r.role ?? "") && !isSecure(r)
        return out
    }
}

// MARK: - apps, activate, open

enum Apps {
    static func list() -> [JSON] {
        let apps = onMain { NSWorkspace.shared.runningApplications.filter { $0.activationPolicy == .regular } }
        let frontPid = AX.frontApp()?.processIdentifier
        var windowsByPid: [pid_t: [JSON]] = [:]
        if let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] {
            for w in list {
                guard let pid = (w[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                      (w[kCGWindowLayer as String] as? NSNumber)?.intValue == 0,
                      let bd = w[kCGWindowBounds as String] as? NSDictionary,
                      let r = CGRect(dictionaryRepresentation: bd as CFDictionary) else { continue }
                let title = w[kCGWindowName as String] as? String
                windowsByPid[pid, default: []].append(["title": title ?? NSNull(), "frame": [r.origin.x, r.origin.y, r.width, r.height]])
            }
        }
        return apps.map { a in
            [
                "name": a.localizedName ?? NSNull(),
                "bundle_id": a.bundleIdentifier ?? NSNull(),
                "pid": Int(a.processIdentifier),
                "frontmost": a.processIdentifier == frontPid,
                "windows": windowsByPid[a.processIdentifier] ?? [],
            ]
        }
    }

    static func frontmost() -> JSON {
        guard let a = AX.frontApp() else { return [:] }
        return ["name": a.localizedName ?? NSNull(), "bundle_id": a.bundleIdentifier ?? NSNull(), "pid": Int(a.processIdentifier)]
    }

    static func activate(_ p: Params) throws -> JSON {
        var target: NSRunningApplication?
        if let pid = try p.int("pid") {
            target = NSRunningApplication(processIdentifier: pid_t(pid))
        } else if let bid = try p.string("bundle_id") {
            target = NSRunningApplication.runningApplications(withBundleIdentifier: bid).first
        } else {
            throw badRequest("activate needs 'bundle_id' or 'pid'")
        }
        guard let app = target, !app.isTerminated else { throw WireError("not_found", "no such running application") }
        return try InputGate.shared.run(.app) { ctx in
            try InputGate.shared.checkpoint(ctx)
            _ = onMain { app.activate(options: [.activateAllWindows]) }
            var front = false
            for i in 0..<20 {
                try InputGate.shared.pause(ctx, ms: 25)
                if onMain({ NSWorkspace.shared.frontmostApplication?.processIdentifier }) == app.processIdentifier { front = true; break }
                if i == 3 {
                    // Cooperative activation can be refused for an accessory
                    // app; ask the target through Accessibility instead.
                    let el = AXUIElementCreateApplication(app.processIdentifier)
                    AXUIElementSetMessagingTimeout(el, AX.messagingTimeout)
                    AXUIElementSetAttributeValue(el, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
                }
            }
            return ["frontmost": front]
        }
    }

    // Refused file types and app locations: OpenPolicy in Policy.swift.
    static let allowedSchemes: Set<String> = ["http", "https", "mailto", "x-apple.systempreferences"]

    static func open(_ p: Params) throws -> JSON {
        if let path = try p.string("path") {
            let url = try checkedPath(path)
            return try InputGate.shared.run(.app) { ctx in
                try InputGate.shared.checkpoint(ctx)
                let ok = onMain { NSWorkspace.shared.open(url) }
                return ["ok": ok]
            }
        }
        if let s = try p.string("url") {
            guard let url = URL(string: s), let scheme = url.scheme?.lowercased() else { throw badRequest("bad url") }
            // `file:` is not on the allow-list, so a file URL is refused here
            // outright and can never get around the path rules above.
            guard allowedSchemes.contains(scheme), !url.isFileURL else {
                throw WireError("not_permitted", "refusing url scheme '\(scheme)' (allowed: \(allowedSchemes.sorted().joined(separator: ", ")))")
            }
            return try InputGate.shared.run(.app) { ctx in
                try InputGate.shared.checkpoint(ctx)
                let ok = onMain { NSWorkspace.shared.open(url) }
                return ["ok": ok]
            }
        }
        if let bid = try p.string("bundle_id") {
            guard let appURL = onMain({ NSWorkspace.shared.urlForApplication(withBundleIdentifier: bid) }) else {
                throw WireError("not_found", "no application with bundle id \(bid)")
            }
            return try launch(appURL)
        }
        if let name = try p.string("app") ?? p.string("name") {
            guard OpenPolicy.appName(name) != nil else {
                throw WireError("not_permitted", "an application name may not contain '/', '..', ':' or start with '.' or '~'; use 'path' for files")
            }
            guard let appURL = appURL(named: name) else {
                throw WireError("not_found", "no application named '\(name)'")
            }
            return try launch(appURL)
        }
        throw badRequest("open needs 'path', 'url', 'bundle_id' or 'app'")
    }

    /// Standardise a path for `open` (tilde, `..`, symlinks, trailing slash)
    /// and apply OpenPolicy. Returns the resolved file URL to open.
    static func checkedPath(_ raw: String) throws -> URL {
        guard !raw.isEmpty, !raw.contains("\0") else { throw badRequest("bad path") }
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let expanded = (raw as NSString).expandingTildeInPath
        guard expanded.hasPrefix("/") else { throw badRequest("path must be absolute (or start with ~)") }
        let given = OpenPolicy.lexicalStandardize(expanded)
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: given, isDirectory: &isDir) else { throw WireError("not_found", "no such file") }
        let resolvedURL = URL(fileURLWithPath: given).resolvingSymlinksInPath()
        let resolved = OpenPolicy.lexicalStandardize(resolvedURL.path)
        guard fm.fileExists(atPath: resolved, isDirectory: &isDir) else { throw WireError("not_found", "no such file") }
        let rv = try? resolvedURL.resourceValues(forKeys: [.isApplicationKey, .isPackageKey])
        let isApp = rv?.isApplication ?? false
        let isExec = !isDir.boolValue && fm.isExecutableFile(atPath: resolved)
        if let why = OpenPolicy.pathRefusal(given: given, resolved: resolved, isApplication: isApp,
                                             isExecutableFile: isExec, home: home) {
            throw WireError("not_permitted", why)
        }
        return URL(fileURLWithPath: resolved, isDirectory: isDir.boolValue)
    }

    private static func launch(_ appURL: URL) throws -> JSON {
        // Launching by name or bundle id follows the same location rule as
        // `open {path}`; an app that is already running is only brought forward.
        let resolvedURL = appURL.resolvingSymlinksInPath()
        let resolved = OpenPolicy.lexicalStandardize(resolvedURL.path)
        let running = onMain {
            NSWorkspace.shared.runningApplications.contains {
                $0.bundleURL.map { OpenPolicy.lexicalStandardize($0.resolvingSymlinksInPath().path) } == resolved
            }
        }
        if let why = OpenPolicy.launchRefusal(resolved: resolved, alreadyRunning: running,
                                               home: FileManager.default.homeDirectoryForCurrentUser.path) {
            throw WireError("not_permitted", why)
        }
        return try InputGate.shared.run(.app) { ctx in
            try InputGate.shared.checkpoint(ctx)
            let sem = DispatchSemaphore(value: 0)
            var failure: String?
            var launched: NSRunningApplication?
            let cfg = NSWorkspace.OpenConfiguration()
            cfg.activates = true
            NSWorkspace.shared.openApplication(at: appURL, configuration: cfg) { app, err in
                failure = err?.localizedDescription
                launched = app
                sem.signal()
            }
            if sem.wait(timeout: .now() + 8) == .timedOut { return ["ok": true, "pending": true] }
            if let f = failure { throw WireError("not_found", f) }
            var r: JSON = ["ok": true]
            if let a = launched {
                r["pid"] = Int(a.processIdentifier)
                r["bundle_id"] = a.bundleIdentifier ?? NSNull()
            }
            return r
        }
    }

    /// An application by its display name ("TextEdit", "Notes", "textedit.app"),
    /// looked up in the standard application folders only. Never a path.
    static func appURL(named raw: String) -> URL? {
        guard let name = OpenPolicy.appName(raw) else { return nil }
        let fm = FileManager.default
        let home = fm.homeDirectoryForCurrentUser.path
        let dirs = ["/Applications", "/System/Applications", "/System/Applications/Utilities",
                    "/Applications/Utilities", home + "/Applications", "/System/Library/CoreServices"]
        // Exact (case-insensitive) file name first.
        for d in dirs {
            guard let items = try? fm.contentsOfDirectory(atPath: d) else { continue }
            if let hit = items.first(where: { $0.lowercased() == name.lowercased() + ".app" }) {
                return URL(fileURLWithPath: d).appendingPathComponent(hit)
            }
        }
        // Then a running app with that localized name.
        let running = onMain { NSWorkspace.shared.runningApplications }
        if let a = running.first(where: { ($0.localizedName ?? "").lowercased() == name.lowercased() }), let u = a.bundleURL {
            return u
        }
        return nil
    }
}

// MARK: text styles

/// Formatting a planner cannot see in a text area's plain `value`: the runs
/// of text that are bold, italic, underlined, struck through or set in a
/// size other than the body size. Pure: no accessibility calls.
enum TextStyles {
    /// The most UTF-16 units of a text area that are read.
    static let maxUnits = 6000
    static let maxRuns = 40
    static let maxText = 160

    /// One attribute run as the app reported it, in order from offset 0.
    struct Span {
        var text: String
        var fontName: String?      // AXFontName, and AXVisibleName when given
        var size: Double?
        var underline: Bool = false
        var strike: Bool = false
    }

    private struct Style: Equatable {
        var bold = false, italic = false, underline = false, strike = false
        var size: Double? = nil   // only when it differs from the body size
        var plain: Bool { !bold && !italic && !underline && !strike && size == nil }
    }

    static func isBold(_ name: String?) -> Bool {
        guard let n = name?.lowercased() else { return false }
        return ["bold", "semibold", "demibold", "heavy", "black"].contains { n.contains($0) }
    }

    static func isItalic(_ name: String?) -> Bool {
        guard let n = name?.lowercased() else { return false }
        return n.contains("italic") || n.contains("oblique")
    }

    private static func blank(_ s: String) -> Bool {
        s.unicodeScalars.allSatisfy { CharacterSet.whitespacesAndNewlines.contains($0) }
    }

    /// The styled runs to report and whether the list was cut. Plain text
    /// gives an empty list.
    static func runs(_ spans: [Span]) -> (runs: [JSON], more: Bool) {
        // The body size: the one that covers the most characters.
        var bySize: [Double: Int] = [:]
        for s in spans { if let z = s.size { bySize[round1(z), default: 0] += s.text.utf16.count } }
        let body = bySize.max { a, b in a.value != b.value ? a.value < b.value : a.key > b.key }?.key

        struct Group { var style: Style; var at: Int; var text: String }
        var groups: [Group] = []
        var cur: Group? = nil
        var gap = ""
        var offset = 0
        for s in spans {
            let start = offset
            offset += s.text.utf16.count
            if s.text.isEmpty { continue }
            if blank(s.text) {
                if cur != nil { gap += s.text }
                continue
            }
            var st = Style()
            st.bold = isBold(s.fontName)
            st.italic = isItalic(s.fontName)
            st.underline = s.underline
            st.strike = s.strike
            if let z = s.size, let b = body, abs(z - b) >= 1 { st.size = round1(z) }
            if var c = cur, c.style == st {
                c.text += gap + s.text
                cur = c
            } else {
                if let c = cur { groups.append(c) }
                cur = Group(style: st, at: start, text: s.text)
            }
            gap = ""
        }
        if let c = cur { groups.append(c) }

        var out: [JSON] = []
        var more = false
        for g in groups where !g.style.plain {
            if out.count >= maxRuns { more = true; break }
            // Leading and trailing blanks are dropped (the offset moves with
            // them); newlines inside the run are kept.
            let trimmed = g.text.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            let lead = g.text.utf16.count - String(g.text.drop(while: { $0.unicodeScalars.allSatisfy { CharacterSet.whitespacesAndNewlines.contains($0) } })).utf16.count
            var text = trimmed
            if text.count > maxText { text = String(text.prefix(maxText - 1)) + "\u{2026}" }
            var o: JSON = ["at": g.at + lead, "text": text]
            if g.style.bold { o["bold"] = true }
            if g.style.italic { o["italic"] = true }
            if g.style.underline { o["underline"] = true }
            if g.style.strike { o["strike"] = true }
            if let z = g.style.size { o["size"] = z }
            out.append(o)
        }
        return (out, more)
    }

    /// Reads the styled runs of a text area through AXAttributedStringForRange.
    /// Any failure gives nil: the caller then reports no styles.
    static func read(_ el: AXUIElement, text: String) -> (runs: [JSON], more: Bool)? {
        let ns = text as NSString
        guard ns.length > 0 else { return nil }
        var len = min(maxUnits, ns.length)
        // Never cut a surrogate pair or a composed character in half.
        if len < ns.length { len = ns.rangeOfComposedCharacterSequence(at: len).location }
        guard len > 0 else { return nil }
        var cfr = CFRange(location: 0, length: len)
        guard let range = AXValueCreate(.cfRange, &cfr) else { return nil }
        AXUIElementSetMessagingTimeout(el, AX.messagingTimeout)
        var v: CFTypeRef?
        guard AXUIElementCopyParameterizedAttributeValue(el, "AXAttributedStringForRange" as CFString, range, &v) == .success,
              let raw = v, CFGetTypeID(raw) == CFAttributedStringGetTypeID() else { return nil }
        let a = raw as! NSAttributedString
        let s = a.string as NSString
        var spans: [Span] = []
        a.enumerateAttributes(in: NSRange(location: 0, length: s.length), options: []) { attrs, r, _ in
            var sp = Span(text: s.substring(with: r))
            var named: [String: Any] = [:]
            for (k, val) in attrs { named[k.rawValue] = val }
            // Keys as declared in HIServices AXTextAttributedString.h.
            if let font = named["AXFont"] as? [String: Any] {
                let names = [font["AXFontName"] as? String, font["AXVisibleName"] as? String].compactMap { $0 }
                sp.fontName = names.isEmpty ? nil : names.joined(separator: " ")
                sp.size = (font["AXFontSize"] as? NSNumber)?.doubleValue
            }
            if let u = named["AXUnderline"] as? NSNumber { sp.underline = u.intValue != 0 }
            if let st = named["AXStrikethrough"] as? NSNumber { sp.strike = st.boolValue }
            spans.append(sp)
        }
        return runs(spans)
    }
}
