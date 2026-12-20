import Foundation

// Pure safety decisions. Nothing in this file touches AppKit, CoreGraphics,
// the window server, the file system or the clock: every input is a value
// and every answer is a value, so `deskd --selftest-pure` (SelfTest.swift)
// can check each rule with table-driven cases without showing anything,
// posting anything or reading the screen. The callers in Safety.swift,
// Overlay.swift, Input.swift and AX.swift gather the facts and act on the
// answers.

// MARK: - Review card keys (rule 4, N1)

enum ReviewKeyCode {
    static let `return`: Int64 = 36
    static let enter: Int64 = 76
    static let escape: Int64 = 53
    static let all: [Int64] = [`return`, enter, escape]
}

/// One key event as seen by a tap while a review card is open.
struct ReviewKeyInput: Equatable {
    var code: Int64
    var isDown: Bool
    var autorepeat: Bool = false
    /// cmd, ctrl, option or shift held.
    var modifiers: Bool = false
}

struct ReviewKeyOutcome: Equatable {
    /// false: not a review key; the tap treats it as it would with no card.
    var handled: Bool
    /// "allow" or "deny" when this key answers the card.
    var decision: String?
    /// Keep the event from the app underneath (only possible for the
    /// active review tap; the listen-only fallback cannot swallow).
    var swallow: Bool
    /// Counts as the person being busy while the card is open (N2). The key
    /// that answers the card does not.
    var activity: Bool

    static let notHandled = ReviewKeyOutcome(handled: false, decision: nil, swallow: false, activity: true)
}

/// Decides what a Return / Enter / Escape does while a card is open.
///
/// - Escape (bare, fresh press) denies any card.
/// - High risk: Return never approves. Only a click on Allow or
///   `overlay.decide` does.
/// - Medium risk: Return approves only when the card has been visible for at
///   least `minVisibleMs`, this is a fresh press (not auto-repeat, and not
///   a key that was already down when the card appeared), and no other key
///   was pressed in the `typingQuietMs` before it.
/// - A bare Return / Enter / Escape key-down is swallowed while the card is
///   open whether it answers or is ignored, so it never lands in the person's
///   app by surprise. A key-up is swallowed only when its key-down was; the
///   key-up of a press the app already saw (down before the card) is passed
///   through so the app never sees a stuck key.
struct ReviewKeyTracker {
    static let minVisibleMs: Double = 600
    /// A Return that follows other typing within this long is part of that
    /// typing (the end of a line in the person's own document), not an
    /// answer to the card.
    static let typingQuietMs: Double = 1000

    let risk: String
    /// Keys that were down when the card appeared.
    private(set) var heldAtOpen: Set<Int64>
    /// Keys whose key-down this card swallowed.
    private(set) var swallowedDowns: Set<Int64> = []
    /// Monotonic ms when the card became visible; nil until then.
    var shownAtMs: Double?
    /// Monotonic ms of the last key-down that was not a bare review key.
    private(set) var lastOtherKeyDownMs: Double?
    /// false when the swallowing tap could not be installed: a Return then
    /// also lands in the app underneath, so it was typed at that app, not at
    /// the card, and never approves. Escape still denies.
    var keysCaptured: Bool = true

    /// `lastInputBeforeOpenMs`: when the person last touched the keyboard or
    /// mouse before the card appeared, so typing that was already under way
    /// counts for the typing-quiet rule.
    init(risk: String, heldAtOpen: Set<Int64>, shownAtMs: Double? = nil, lastInputBeforeOpenMs: Double? = nil) {
        self.risk = risk
        self.heldAtOpen = heldAtOpen
        self.shownAtMs = shownAtMs
        self.lastOtherKeyDownMs = lastInputBeforeOpenMs
    }

    mutating func handle(_ k: ReviewKeyInput, nowMs: Double) -> ReviewKeyOutcome {
        let isReturn = k.code == ReviewKeyCode.return || k.code == ReviewKeyCode.enter
        let isEscape = k.code == ReviewKeyCode.escape
        if k.isDown && (!(isReturn || isEscape) || k.modifiers) { lastOtherKeyDownMs = nowMs }
        guard isReturn || isEscape else { return .notHandled }
        if !k.isDown {
            if heldAtOpen.remove(k.code) != nil {
                // The app saw this key's down before the card: let it have the up.
                return ReviewKeyOutcome(handled: true, decision: nil, swallow: false, activity: true)
            }
            if swallowedDowns.remove(k.code) != nil {
                return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
            }
            // A key-up without its key-down: never an answer; passing it on
            // cannot leave a key stuck in the app.
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: false, activity: true)
        }
        // With a modifier the key belongs to the app (cmd+Return etc.).
        if k.modifiers { return .notHandled }
        if heldAtOpen.contains(k.code) {
            // Still held from before the card: auto-repeat of an old press.
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
        }
        swallowedDowns.insert(k.code)
        if k.autorepeat {
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
        }
        if isEscape {
            return ReviewKeyOutcome(handled: true, decision: "deny", swallow: true, activity: false)
        }
        if risk == "high" || !keysCaptured {
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
        }
        guard let shown = shownAtMs, nowMs - shown >= ReviewKeyTracker.minVisibleMs else {
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
        }
        if let other = lastOtherKeyDownMs, nowMs - other < ReviewKeyTracker.typingQuietMs {
            // Mid-typing: this Return belongs to what the person is writing.
            return ReviewKeyOutcome(handled: true, decision: nil, swallow: true, activity: true)
        }
        return ReviewKeyOutcome(handled: true, decision: "allow", swallow: true, activity: false)
    }
}

// MARK: - Review card outcome (N2)

enum ReviewPolicy {
    /// What a timeout means. `high` always denies. `medium` with
    /// `on_timeout: "allow"` denies with reason `user_active` when the person
    /// was seen using the machine while the card was open.
    static func timeoutOutcome(risk: String, onTimeout: String, userActive: Bool) -> (effective: String, reason: String?) {
        if risk == "high" { return ("deny", nil) }
        if onTimeout == "allow" {
            return userActive ? ("deny", "user_active") : ("allow", nil)
        }
        return ("deny", nil)
    }

    /// Kinds noted while the card was open, oldest first
    /// ("key", "mouse_down", "mouse_up", "mouse_move", "scroll"). The key
    /// that answers a card is never noted (ReviewKeyOutcome.activity). A
    /// click answer arrives as a mouse-down the listen tap noted just before
    /// the card saw it, so for `via: "click"` the last mouse-down is the
    /// answer and is not counted. `overflow` means more was seen than kept.
    static func userActive(kinds: [String], overflow: Bool, via: String?) -> Bool {
        if overflow { return true }
        var k = kinds
        if via == "click", let i = k.lastIndex(of: "mouse_down") {
            k.remove(at: i)
        }
        return !k.isEmpty
    }

    /// The line on the card that says how to answer it.
    static func hint(risk: String, keysCaptured: Bool = true) -> String {
        risk == "high" || !keysCaptured ? "Click Allow to approve · Esc to cancel" : "Return to approve · Esc to cancel"
    }

    /// The small key hint drawn inside the Allow button.
    static func allowButtonHint(risk: String, keysCaptured: Bool = true) -> String {
        risk == "high" || !keysCaptured ? "click" : "return"
    }

    /// A click on one of the card's buttons. Deny always counts. Allow counts
    /// only once the card has been visible for `ReviewKeyTracker.minVisibleMs`,
    /// so a click that was already on its way when the card appeared under
    /// the pointer cannot approve it.
    static func clickDecision(onAllow: Bool, visibleMs: Double?) -> String? {
        if !onAllow { return "deny" }
        guard let v = visibleMs, v >= ReviewKeyTracker.minVisibleMs else { return nil }
        return "allow"
    }

    /// The countdown note ("Allows in 4s" / "Denies in 4s").
    static func countdownEffective(risk: String, onTimeout: String, userActiveSoFar: Bool) -> String {
        timeoutOutcome(risk: risk, onTimeout: onTimeout, userActive: userActiveSoFar).effective
    }
}

// MARK: - Input gate ordering (rules 1, 2, 4, 5, 7; N4, N5)

enum GatePolicy {
    /// The error code an input method fails with before posting anything, or
    /// nil to go ahead. Order matters: a latched stop beats everything, an
    /// input monitor that is down means nothing else can be trusted, a system
    /// prompt is reported as such even while the person is also active.
    static func preflightRefusal(stopped: Bool, tapAlive: Bool, systemPrompt: String?,
                                 idleMs: Double, guardMs: Double, reviewOpen: Bool) -> String? {
        if stopped { return "stopped" }
        if !tapAlive { return "not_permitted" }
        if systemPrompt != nil { return "system_prompt" }
        if idleMs < guardMs { return "user_active" }
        if reviewOpen { return "user_active" }
        return nil
    }

    /// Checked immediately before every posted event and between the parts
    /// of an action. Returns the interruption reason or nil:
    /// "stopped", "user_input", "system_prompt", "review_open".
    static func interruption(stopped: Bool, userSeqChanged: Bool, idleMs: Double, guardMs: Double,
                             systemPrompt: String?, reviewOpen: Bool) -> String? {
        if stopped { return "stopped" }
        if userSeqChanged || idleMs < guardMs { return "user_input" }
        if systemPrompt != nil { return "system_prompt" }
        if reviewOpen { return "review_open" }
        return nil
    }

    /// The wire error code for an interruption that came before anything was
    /// posted.
    static func errorCode(forInterruption reason: String) -> String {
        switch reason {
        case "stopped": return "stopped"
        case "system_prompt": return "system_prompt"
        default: return "user_active"
        }
    }
}

// MARK: - System prompts (rule 7, N4)

/// One on-screen window from the window server's list.
struct WindowRow: Equatable {
    var owner: String
    var name: String?
    var layer: Int
    var alpha: Double
    var width: Double
    var height: Double
}

enum SystemPromptPolicy {
    /// Processes whose visible windows are macOS asking the person something
    /// (a password, a permission, a security decision). While one is on
    /// screen the helper posts nothing: an assistant must never answer the
    /// system for the person. Every entry here only shows windows while it
    /// is asking; processes that always own on-screen windows (Dock,
    /// WindowServer, Control Centre, loginwindow, NotificationCenter,
    /// Spotlight) are deliberately absent, because a match blocks all input.
    static let owners: [String: String] = [
        "SecurityAgent": "authorization and keychain password dialogs (admin rights, keychain access)",
        "UserNotificationCenter": "CFUserNotification alerts raised by system daemons, including some permission alerts",
        "CoreServicesUIAgent": "Gatekeeper and quarantine dialogs (\"downloaded from the Internet\", \"cannot be opened\")",
        "universalAccessAuthWarn": "the \"would like to control this computer using accessibility features\" prompt",
        "coreautha": "LocalAuthentication agent: Touch ID / password sheet for system authentication",
        "coreauthd": "LocalAuthentication daemon, should it own the authentication UI on some releases",
        "LocalAuthentication UI": "LocalAuthentication UI process name used on some releases",
        "authorizationhost": "authorization plugin host that draws login-style password prompts",
        "tccd": "privacy (TCC) consent prompts on releases where tccd owns the alert window",
    ]

    /// SystemUIServer always owns the menu-bar extras, so it counts only for
    /// a window that is not in the menu-bar layers and whose title reads like
    /// a permission alert.
    static let systemUIServer = "SystemUIServer"
    static let menuBarLayers: Set<Int> = [24, 25]   // kCGMainMenuWindowLevel, kCGStatusWindowLevel
    static let alertWords = ["would like to", "wants to", "permission", "password", "allow access", "access to"]

    static let minWidth: Double = 120
    static let minHeight: Double = 60

    /// Reported as the owner when the window list could not be read: the
    /// helper cannot tell whether the system is asking something, so it
    /// posts nothing until it can.
    static let unreadable = "window list unavailable"

    /// Owner of the first visible system prompt window, or nil. `nil` rows
    /// (the window list could not be read) fail closed.
    static func detect(_ rows: [WindowRow]?) -> String? {
        guard let rows = rows else { return unreadable }
        for r in rows {
            guard r.alpha > 0.01, r.width >= minWidth, r.height >= minHeight else { continue }
            if owners[r.owner] != nil { return r.owner }
            if r.owner == systemUIServer, !menuBarLayers.contains(r.layer),
               let n = r.name?.lowercased(), alertWords.contains(where: { n.contains($0) }) {
                return r.owner
            }
        }
        return nil
    }
}

// MARK: - Which window to read

enum WindowPolicy {
    /// What an app can name as its focused window and mean it: a window, or
    /// something that sits in front of one. A Save sheet is the thing to read.
    static let windowLike: Set<String> = ["AXWindow", "AXSheet", "AXDrawer", "AXPopover", "AXSystemDialog"]

    /// True when the app's focused "window" should be passed over for a real
    /// window from its list: there is none, or it is no window at all
    /// (Finder names its desktop, a scroll area). A role that could not be
    /// read is left alone.
    static func passOver(focusedRole: String?, hasFocused: Bool) -> Bool {
        if !hasFocused { return true }
        guard let r = focusedRole else { return false }
        return !windowLike.contains(r)
    }
}

// MARK: - Where a window is (location memory)

enum FolderPolicy {
    /// The folder a window shows, from the paths of the items in it: the
    /// parent that at least `share` of them have in common, when there are
    /// enough of them to tell. A search-results window (items from many
    /// folders) gives nil.
    static func commonParent(_ paths: [String], minItems: Int = 1, share: Double = 0.6) -> String? {
        var counts: [String: Int] = [:]
        var n = 0
        for p in paths {
            let std = OpenPolicy.lexicalStandardize(p)
            guard std != "/" else { continue }
            var parts = std.split(separator: "/")
            parts.removeLast()
            counts["/" + parts.joined(separator: "/"), default: 0] += 1
            n += 1
        }
        guard n >= minItems, let best = counts.max(by: { $0.value < $1.value }) else { return nil }
        guard Double(best.value) / Double(n) >= share, best.key != "/" else { return nil }
        return best.key
    }

    /// Whether `paths`, in order, walk down one branch: each the parent of
    /// the next. That is what Finder's path bar holds, and never what a
    /// folder's own items look like.
    static func isChain(_ paths: [String]) -> Bool {
        guard !paths.isEmpty else { return false }
        let std = paths.map { OpenPolicy.lexicalStandardize($0) }
        for i in 1..<std.count {
            let parent = std[i - 1] == "/" ? "/" : std[i - 1] + "/"
            guard std[i].hasPrefix(parent), std[i] != std[i - 1],
                  !std[i].dropFirst(parent.count).contains("/") else { return false }
        }
        return true
    }

    /// The folder a Finder window shows, from its path bar when it has one.
    /// The bar ends at the window's folder, or at the item selected in it;
    /// the window's title is the folder's name, so the deepest entry with
    /// that name is the folder. `names` are the entries as Finder shows them
    /// (a localised or extension-less name can differ from the path's last
    /// part); `lastIsFolder` says whether the last entry is a directory.
    /// Without a title match: the last entry when it is a folder, else its
    /// parent. No bar: the folder the items share.
    static func folder(pathBar: [String], names: [String] = [], title: String?, lastIsFolder: Bool = true,
                       items: [String]) -> String? {
        let bar = pathBar.map { OpenPolicy.lexicalStandardize($0) }
        if isChain(bar) {
            if let t = title?.lowercased(), !t.isEmpty {
                for i in stride(from: bar.count - 1, through: 0, by: -1) {
                    let last = (bar[i] as NSString).lastPathComponent.lowercased()
                    let shown = i < names.count ? names[i].lowercased() : ""
                    if last == t || shown == t { return bar[i] }
                }
            }
            if lastIsFolder { return bar[bar.count - 1] }
            return bar.count >= 2 ? bar[bar.count - 2] : nil
        }
        let inBar = Set(bar)
        return commonParent(items.filter { !inBar.contains(OpenPolicy.lexicalStandardize($0)) })
    }
}

// MARK: - open / activate by path (N3)

enum OpenPolicy {
    /// File types `open {path}` refuses anywhere: they run code, install
    /// something, mount something, or are location files that send the
    /// system to another URL or file without the URL allow-list.
    static let refusedExtensions: Set<String> = [
        // installers and disk images
        "pkg", "mpkg", "dmg",
        // scripts and runnable documents
        "command", "sh", "bash", "zsh", "csh", "tool", "py", "rb", "pl", "jar",
        "scpt", "scptd", "applescript", "workflow", "action", "terminal", "shortcut",
        // location files (open whatever URL or path they hold)
        "webloc", "inetloc", "fileloc", "url",
        // system extensions and profiles that install on open
        "prefpane", "mobileconfig", "saver", "wdgt",
    ]

    /// The only places an `.app` bundle may be opened from by path.
    /// `~` is replaced with the home directory by the caller. The two
    /// Cryptexes roots are where macOS keeps Safari (and other cryptex apps);
    /// `/Applications/Safari.app` is a symlink into them, and the check runs
    /// on the resolved path. They are sealed system locations.
    static let appRoots = ["/Applications", "/System/Applications", "/System/Library/CoreServices", "~/Applications",
                           "/System/Volumes/Preboot/Cryptexes/App/System/Applications",
                           "/System/Cryptexes/App/System/Applications"]

    /// Lexical standardisation: absolute path, no `.` or `..` components,
    /// no repeated or trailing slash. Symlinks are resolved by the caller
    /// before and after this, on the real file system.
    static func lexicalStandardize(_ path: String) -> String {
        var out: [Substring] = []
        for c in path.split(separator: "/", omittingEmptySubsequences: true) {
            if c == "." { continue }
            if c == ".." { if !out.isEmpty { out.removeLast() }; continue }
            out.append(c)
        }
        return "/" + out.joined(separator: "/")
    }

    static func ext(_ path: String) -> String {
        let last = path.split(separator: "/").last.map(String.init) ?? ""
        guard let dot = last.lastIndex(of: "."), dot != last.startIndex else { return "" }
        return String(last[last.index(after: dot)...]).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    static func isInside(_ path: String, _ root: String) -> Bool {
        path == root || path.hasPrefix(root.hasSuffix("/") ? root : root + "/")
    }

    /// Why `open {path}` must refuse, or nil to allow.
    /// - `given`: the path as asked for, tilde-expanded and lexically standardised.
    /// - `resolved`: the same with every symlink resolved, then standardised.
    /// - `isApplication`: the resolved item is an application bundle (by
    ///   extension or by what Launch Services says it is).
    /// - `isExecutableFile`: a regular file with an execute bit.
    static func pathRefusal(given: String, resolved: String, isApplication: Bool, isExecutableFile: Bool, home: String) -> String? {
        for p in [given, resolved] {
            let e = ext(p)
            if refusedExtensions.contains(e) { return "refusing to open .\(e) files (they can run code or redirect)" }
        }
        if isApplication || ext(resolved) == "app" || ext(given) == "app" {
            let roots = appRoots.map { $0.hasPrefix("~/") ? home + String($0.dropFirst(1)) : $0 }
            if !roots.contains(where: { isInside(resolved, $0) }) {
                return "refusing to open an application outside /Applications, /System/Applications, /System/Library/CoreServices or ~/Applications"
            }
            return nil
        }
        if isExecutableFile { return "refusing to open an executable file" }
        return nil
    }

    /// Why launching an application found by name or bundle id must be
    /// refused, or nil. The same location rule as `open {path}`; an app
    /// that is already running is only brought forward, so it is allowed.
    static func launchRefusal(resolved: String, alreadyRunning: Bool, home: String) -> String? {
        if alreadyRunning { return nil }
        return pathRefusal(given: resolved, resolved: resolved, isApplication: true, isExecutableFile: false, home: home)
    }

    /// An application NAME for `open {app}` (never a path). Returns the name
    /// to look up (".app" dropped) or nil when it must be refused.
    static func appName(_ raw: String) -> String? {
        var name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.lowercased().hasSuffix(".app") { name = String(name.dropLast(4)).trimmingCharacters(in: .whitespacesAndNewlines) }
        guard !name.isEmpty, name.count <= 100 else { return nil }
        if name.contains("/") || name.contains("..") || name.contains(":") || name.hasPrefix(".") || name.hasPrefix("~") { return nil }
        if name.unicodeScalars.contains(where: { $0.value < 0x20 || $0.value == 0x7f }) { return nil }
        return name
    }
}
