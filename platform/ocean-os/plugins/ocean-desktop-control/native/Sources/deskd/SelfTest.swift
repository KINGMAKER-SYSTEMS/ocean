import Foundation

/// `deskd --selftest-pure`: table-driven checks of the pure safety decisions
/// in Policy.swift. It runs before NSApplication, the event taps, the
/// overlay or capture are touched: nothing is shown, posted, captured,
/// spoken or recorded. Prints one line per failure and a summary line;
/// exits 1 on any failure.
enum SelfTest {
    private static var cases = 0
    private static var failures = 0

    private static func check(_ ok: Bool, _ what: String) {
        cases += 1
        if !ok {
            failures += 1
            print("FAIL \(what)")
        }
    }

    static func run() -> Int32 {
        reviewKeys()
        reviewOutcome()
        gate()
        systemPrompt()
        openPaths()
        appNames()
        followUps()
        menuMatch()
        textStyles()
        print("selftest-pure: \(cases) cases, \(failures) failures")
        return failures == 0 ? 0 : 1
    }

    // MARK: N1

    private static let R = ReviewKeyCode.return, E = ReviewKeyCode.enter, ESC = ReviewKeyCode.escape

    private static func down(_ c: Int64, rep: Bool = false, mods: Bool = false) -> ReviewKeyInput {
        ReviewKeyInput(code: c, isDown: true, autorepeat: rep, modifiers: mods)
    }
    private static func up(_ c: Int64) -> ReviewKeyInput { ReviewKeyInput(code: c, isDown: false) }

    /// Run a key sequence; returns the outcomes. Card shown at t=1000.
    private static func seq(_ risk: String, held: Set<Int64> = [], shown: Double? = 1000,
                            _ steps: [(ReviewKeyInput, Double)]) -> [ReviewKeyOutcome] {
        var t = ReviewKeyTracker(risk: risk, heldAtOpen: held, shownAtMs: shown)
        return steps.map { t.handle($0.0, nowMs: $0.1) }
    }

    private static func reviewKeys() {
        typealias Row = (String, String, Set<Int64>, Double?, [(ReviewKeyInput, Double)], [String?], [Bool])
        // name, risk, held at open, shown at, steps (key, now), expected decisions, expected swallow
        let rows: [Row] = [
            ("high: Return long after the card appeared never approves", "high", [], 1000,
             [(down(R), 5000), (up(R), 5050)], [nil, nil], [true, true]),
            ("high: Enter never approves", "high", [], 1000,
             [(down(E), 9000), (up(E), 9050)], [nil, nil], [true, true]),
            ("high: Escape denies", "high", [], 1000,
             [(down(ESC), 1010)], ["deny"], [true]),
            ("medium: Escape denies at once (no visible-time rule for deny)", "medium", [], 1000,
             [(down(ESC), 1001)], ["deny"], [true]),
            ("medium: Return at 599 ms is ignored and swallowed", "medium", [], 1000,
             [(down(R), 1599), (up(R), 1650)], [nil, nil], [true, true]),
            ("medium: Return at 600 ms approves", "medium", [], 1000,
             [(down(R), 1600)], ["allow"], [true]),
            ("medium: Enter after 600 ms approves", "medium", [], 1000,
             [(down(E), 2000)], ["allow"], [true]),
            ("medium: early Return ignored, a fresh press later approves", "medium", [], 1000,
             [(down(R), 1100), (up(R), 1150), (down(R), 1800)], [nil, nil, "allow"], [true, true, true]),
            ("medium: Return before the card is drawn is ignored", "medium", [], nil,
             [(down(R), 50_000)], [nil], [true]),
            ("medium: auto-repeat Return never approves", "medium", [], 1000,
             [(down(R, rep: true), 3000), (down(R, rep: true), 3030)], [nil, nil], [true, true]),
            ("medium: Return already down at open: its repeats are ignored, its key-up passes to the app", "medium", [R], 1000,
             [(down(R, rep: true), 2000), (down(R), 2100), (up(R), 2200)], [nil, nil, nil], [true, true, false]),
            ("medium: held-at-open Return released, then pressed fresh: approves", "medium", [R], 1000,
             [(up(R), 1200), (down(R), 1700)], [nil, "allow"], [false, true]),
            ("medium: key-up without its key-down is no answer and passes", "medium", [], 1000,
             [(up(R), 3000)], [nil], [false]),
            ("medium: cmd+Return belongs to the app", "medium", [], 1000,
             [(down(R, mods: true), 3000)], [nil], [false]),
            ("high: auto-repeat Escape does not deny", "high", [], 1000,
             [(down(ESC, rep: true), 3000)], [nil], [true]),
        ]
        for (name, risk, held, shown, steps, dec, sw) in rows {
            let out = seq(risk, held: held, shown: shown, steps)
            check(out.map { $0.decision } == dec, "\(name): decisions \(out.map { $0.decision ?? "-" })")
            check(out.map { $0.swallow } == sw, "\(name): swallow \(out.map { $0.swallow })")
            check(out.allSatisfy { $0.handled || $0 == .notHandled }, "\(name): handled flag")
        }
        // Non-review keys are never handled.
        var t = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 0)
        check(t.handle(ReviewKeyInput(code: 0, isDown: true), nowMs: 5000) == .notHandled, "letter key is not a review key")
        // The answering key is not activity; an ignored one is.
        let a = seq("medium", [(down(R), 1100), (down(R), 1700)])
        check(a[0].activity && !a[1].activity, "ignored Return counts as activity, answering Return does not")
        let h = seq("high", [(down(R), 5000), (down(ESC), 5100)])
        check(h[0].activity && !h[1].activity, "high: ignored Return is activity, answering Escape is not")
    }

    // MARK: N2

    private static func reviewOutcome() {
        let rows: [(String, String, Bool, String, String?)] = [
            // risk, on_timeout, user active -> effective, reason
            ("medium", "allow", false, "allow", nil),
            ("medium", "allow", true, "deny", "user_active"),
            ("medium", "deny", false, "deny", nil),
            ("medium", "deny", true, "deny", nil),
            ("high", "allow", false, "deny", nil),
            ("high", "allow", true, "deny", nil),
            ("high", "deny", true, "deny", nil),
        ]
        for (risk, onT, active, eff, reason) in rows {
            let o = ReviewPolicy.timeoutOutcome(risk: risk, onTimeout: onT, userActive: active)
            check(o.effective == eff && o.reason == reason,
                  "timeout \(risk)/\(onT)/active=\(active) -> \(eff)/\(reason ?? "nil") (got \(o.effective)/\(o.reason ?? "nil"))")
        }
        let ua: [([String], Bool, String?, Bool)] = [
            ([], false, "timeout", false),
            (["mouse_move"], false, "timeout", true),
            (["key"], false, "timeout", true),
            (["mouse_down"], false, "click", false),               // the answering click only
            (["mouse_move", "mouse_down"], false, "click", true),  // moved, then clicked
            (["mouse_down", "mouse_down"], false, "click", true),  // an earlier click elsewhere
            (["mouse_down"], false, "timeout", true),
            ([], true, "timeout", true),                           // overflow
            ([], false, "key", false),
        ]
        for (kinds, overflow, via, want) in ua {
            check(ReviewPolicy.userActive(kinds: kinds, overflow: overflow, via: via) == want,
                  "user_active(\(kinds), overflow \(overflow), via \(via ?? "nil")) == \(want)")
        }
        check(ReviewPolicy.hint(risk: "high") == "Click Allow to approve · Esc to cancel", "high hint text")
        check(ReviewPolicy.hint(risk: "medium").hasPrefix("Return"), "medium hint keeps Return")
        check(ReviewPolicy.allowButtonHint(risk: "high") == "click", "high Allow button says click")
        check(ReviewPolicy.countdownEffective(risk: "medium", onTimeout: "allow", userActiveSoFar: true) == "deny",
              "countdown says Denies once the person was busy")
    }

    // MARK: N4 / N5 gate ordering

    private static func gate() {
        func pre(_ stopped: Bool = false, tap: Bool = true, prompt: String? = nil, idle: Double = 5000, review: Bool = false) -> String? {
            GatePolicy.preflightRefusal(stopped: stopped, tapAlive: tap, systemPrompt: prompt, idleMs: idle, guardMs: 700, reviewOpen: review)
        }
        check(pre() == nil, "preflight: all clear")
        check(pre(true, prompt: "SecurityAgent") == "stopped", "preflight: stop beats system prompt")
        check(pre(tap: false, prompt: "SecurityAgent") == "not_permitted", "preflight: dead tap beats system prompt")
        check(pre(prompt: "SecurityAgent") == "system_prompt", "preflight: system prompt refuses")
        check(pre(prompt: "SecurityAgent", idle: 10) == "system_prompt", "preflight: system prompt reported even while the person is active")
        check(pre(idle: 699) == "user_active", "preflight: guard window")
        check(pre(review: true) == "user_active", "preflight: review card open")
        func mid(_ stopped: Bool = false, seq: Bool = false, idle: Double = 5000, prompt: String? = nil, review: Bool = false) -> String? {
            GatePolicy.interruption(stopped: stopped, userSeqChanged: seq, idleMs: idle, guardMs: 700, systemPrompt: prompt, reviewOpen: review)
        }
        check(mid() == nil, "checkpoint: all clear")
        check(mid(true) == "stopped", "checkpoint: stop")
        check(mid(seq: true) == "user_input", "checkpoint: new user input")
        check(mid(idle: 100) == "user_input", "checkpoint: inside guard window")
        check(mid(prompt: "coreautha") == "system_prompt", "checkpoint: system prompt appeared mid-action")
        check(mid(review: true) == "review_open", "checkpoint: review card opened mid-action")
        check(GatePolicy.errorCode(forInterruption: "system_prompt") == "system_prompt", "error code system_prompt")
        check(GatePolicy.errorCode(forInterruption: "review_open") == "user_active", "error code for a card opened before posting")
        check(GatePolicy.errorCode(forInterruption: "user_input") == "user_active", "error code user_active")
        check(GatePolicy.errorCode(forInterruption: "stopped") == "stopped", "error code stopped")
    }

    // MARK: N4 detection

    private static func w(_ owner: String, _ name: String? = nil, layer: Int = 0, alpha: Double = 1, _ wd: Double = 420, _ ht: Double = 220) -> WindowRow {
        WindowRow(owner: owner, name: name, layer: layer, alpha: alpha, width: wd, height: ht)
    }

    private static func systemPrompt() {
        // What a normal desktop looks like: must never match.
        let desktop: [WindowRow] = [
            w("Dock", "Dock", layer: 20, 1920, 1080),
            w("Dock", nil, layer: -2147483624, 1920, 1080),
            w("WindowServer", "Menubar", layer: 24, 1920, 24),
            w("WindowServer", "StatusIndicator", layer: 25, 200, 24),
            w("Control Centre", nil, layer: 25, 300, 24),
            w("Control Center", "Control Center", layer: 25, 320, 480),
            w("loginwindow", nil, layer: 2147483631, alpha: 0, 1920, 1080),
            w("NotificationCenter", "Notification Center", layer: 23, 380, 120),
            w("Spotlight", "Spotlight", layer: 8, 680, 60),
            w("SystemUIServer", "AppleSpell", layer: 25, 30, 24),
            w("SystemUIServer", "Item-0", layer: 25, 30, 24),
            w("SystemUIServer", "Allow access permission", layer: 25, 300, 300),   // menu-bar layer: a menu extra
            w("SystemUIServer", "Some panel", layer: 0, 400, 300),                   // no alert wording
            w("SecurityAgent", nil, layer: 0, 1, 1),                                  // tiny helper window
            w("SecurityAgent", nil, layer: 0, alpha: 0, 420, 220),                   // transparent
            w("Finder", "Password Recovery", layer: 0, 800, 600),                    // an app's own window
            w("System Settings", "Privacy & Security", layer: 0, 800, 600),
            w("Safari", "Allow access?", layer: 0, 900, 700),
        ]
        check(SystemPromptPolicy.detect(desktop) == nil, "ordinary desktop (Dock, WindowServer, Control Centre, loginwindow shield hidden, menu extras) is not a prompt")
        check(SystemPromptPolicy.detect([]) == nil, "empty window list is not a prompt")
        let positives: [(String, WindowRow)] = [
            ("SecurityAgent", w("SecurityAgent", nil, layer: 1000)),
            ("UserNotificationCenter", w("UserNotificationCenter", nil, layer: 0)),
            ("CoreServicesUIAgent", w("CoreServicesUIAgent", nil, layer: 0)),
            ("universalAccessAuthWarn", w("universalAccessAuthWarn", nil, layer: 0)),
            ("coreautha", w("coreautha", nil, layer: 0)),
            ("coreauthd", w("coreauthd", nil, layer: 0)),
            ("LocalAuthentication UI", w("LocalAuthentication UI", nil, layer: 0)),
            ("authorizationhost", w("authorizationhost", nil, layer: 0)),
            ("tccd", w("tccd", nil, layer: 0)),
            ("SystemUIServer", w("SystemUIServer", "\"Terminal\" would like to access your Desktop", layer: 0, 420, 200)),
        ]
        for (owner, row) in positives {
            check(SystemPromptPolicy.detect(desktop + [row]) == owner, "prompt owned by \(owner) is detected among ordinary windows")
        }
        check(SystemPromptPolicy.detect([w("SecurityAgent", nil, 119, 200)]) == nil, "under 120 pt wide is not a prompt")
        check(SystemPromptPolicy.detect([w("SecurityAgent", nil, 200, 59)]) == nil, "under 60 pt tall is not a prompt")
        check(SystemPromptPolicy.detect([w("SecurityAgent", nil, 120, 60)]) == "SecurityAgent", "exactly 120x60 is a prompt")
        check(SystemPromptPolicy.detect([w("securityagent", nil)]) == nil, "owner names match exactly")
        check(SystemPromptPolicy.owners.keys.allSatisfy { !["Dock", "WindowServer", "Control Centre", "Control Center", "loginwindow", "SystemUIServer"].contains($0) },
              "owner list holds none of the always-on-screen processes")
    }

    // MARK: N3

    private static func openPaths() {
        let H = "/Users/someone"
        let lex: [(String, String)] = [
            ("/Applications/../tmp/x.app", "/tmp/x.app"),
            ("/tmp/x.app/", "/tmp/x.app"),
            ("//tmp///a/./b/../c", "/tmp/a/c"),
            ("/../../etc", "/etc"),
            ("/", "/"),
        ]
        for (i, o) in lex {
            check(OpenPolicy.lexicalStandardize(i) == o, "standardize \(i) -> \(o) (got \(OpenPolicy.lexicalStandardize(i)))")
        }
        func refused(_ given: String, _ resolved: String? = nil, app: Bool = false, exec: Bool = false) -> Bool {
            OpenPolicy.pathRefusal(given: given, resolved: resolved ?? given, isApplication: app, isExecutableFile: exec, home: H) != nil
        }
        // Apps: only from the four roots (plus the sealed Safari cryptex).
        check(!refused("/Applications/TextEdit.app", app: true), "app in /Applications allowed")
        check(!refused("/Applications/Utilities/Terminal.app", app: true), "app in /Applications/Utilities allowed")
        check(!refused("/System/Applications/Notes.app", app: true), "app in /System/Applications allowed")
        check(!refused("/System/Library/CoreServices/Finder.app", app: true), "app in CoreServices allowed")
        check(!refused(H + "/Applications/Thing.app", app: true), "app in ~/Applications allowed")
        check(!refused("/Applications/Safari.app", "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app", app: true),
              "Safari through its cryptex symlink allowed")
        check(refused("/tmp/Evil.app", app: true), "app in /tmp refused")
        check(refused(H + "/Downloads/Evil.app", app: true), "app in ~/Downloads refused")
        check(refused("/Volumes/Installer/Setup.app", app: true), "app on a mounted volume refused")
        check(refused("/ApplicationsEvil/x.app", app: true), "prefix trick /ApplicationsEvil refused")
        check(refused("/Applications/Link.app", "/tmp/Evil.app", app: true), "symlink in /Applications to an app elsewhere refused")
        check(refused(H + "/Downloads/Thing", app: true), "app bundle without .app extension (Launch Services says app) outside roots refused")
        check(refused("/tmp/notreally.app"), "anything named .app outside the roots refused")
        check(refused("/System/Volumes/Data/Applications/X.app", app: true), "firmlinked Data-volume path is not an allowed root")
        // Types refused anywhere, including under the app roots.
        for e in ["pkg", "mpkg", "dmg", "command", "sh", "tool", "scpt", "scptd", "applescript", "workflow", "action",
                  "terminal", "webloc", "inetloc", "fileloc", "url", "shortcut", "jar", "PKG", "Command"] {
            check(refused("/tmp/x.\(e)"), ".\(e) refused")
            check(refused("/Applications/x.\(e)"), ".\(e) refused inside /Applications too")
        }
        check(refused("/tmp/x.command "), "trailing space does not hide .command")
        check(refused("/tmp/doc.txt", "/tmp/payload.command"), "symlink named .txt to a .command refused")
        check(refused("/tmp/x.webloc", "/tmp/plain.txt"), "symlink named .webloc refused")
        check(refused("/tmp/runme", exec: true), "executable file refused")
        check(!refused("/tmp/report.pdf"), "ordinary document allowed")
        check(!refused(H + "/Documents"), "folder allowed")
        check(!refused("/tmp/.hidden"), "dot file with no extension allowed")
    }

    /// Added after the first review of this file's rules: clicks, an
    /// uncaptured keyboard, launching by name, and an unreadable window list.
    private static func followUps() {
        check(ReviewPolicy.clickDecision(onAllow: false, visibleMs: 0) == "deny", "Deny click counts at once")
        check(ReviewPolicy.clickDecision(onAllow: false, visibleMs: nil) == "deny", "Deny click counts before the card is drawn")
        check(ReviewPolicy.clickDecision(onAllow: true, visibleMs: nil) == nil, "Allow click before the card is drawn is ignored")
        check(ReviewPolicy.clickDecision(onAllow: true, visibleMs: 599) == nil, "Allow click at 599 ms is ignored")
        check(ReviewPolicy.clickDecision(onAllow: true, visibleMs: 600) == "allow", "Allow click at 600 ms approves")

        var t = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        t.keysCaptured = false
        check(t.handle(down(R), nowMs: 6000).decision == nil, "medium Return never approves when keys are not captured")
        check(t.handle(up(R), nowMs: 6050).decision == nil, "its key-up decides nothing")
        check(t.handle(down(E), nowMs: 7000).decision == nil, "medium Enter never approves when keys are not captured")
        var t2 = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        t2.keysCaptured = false
        check(t2.handle(down(ESC), nowMs: 1100).decision == "deny", "Escape still denies when keys are not captured")
        var t3 = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        check(t3.handle(down(R), nowMs: 6000).decision == "allow", "captured medium Return still approves")
        check(ReviewPolicy.hint(risk: "medium", keysCaptured: false).hasPrefix("Click Allow"), "uncaptured medium card says to click")
        check(ReviewPolicy.allowButtonHint(risk: "medium", keysCaptured: false) == "click", "uncaptured medium Allow button says click")

        // A Return in the middle of typing is not an answer.
        let A: Int64 = 0   // the "a" key
        var ty = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        check(ty.handle(down(A), nowMs: 5000).handled == false, "an ordinary key is not a review key")
        check(ty.handle(down(R), nowMs: 5200).decision == nil, "Return 200 ms after typing does not approve")
        _ = ty.handle(up(R), nowMs: 5250)
        check(ty.handle(down(R), nowMs: 5999).decision == nil, "Return 999 ms after typing does not approve")
        _ = ty.handle(up(R), nowMs: 6010)
        check(ty.handle(down(R), nowMs: 6100).decision == "allow", "Return after a second of no typing approves")
        var ty2 = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        _ = ty2.handle(down(R, mods: true), nowMs: 5000)
        check(ty2.handle(down(R), nowMs: 5300).decision == nil, "cmd+Return counts as typing for a following Return")
        var ty3 = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000)
        _ = ty3.handle(down(A), nowMs: 5000)
        check(ty3.handle(down(ESC), nowMs: 5100).decision == "deny", "Escape denies even mid-typing")

        // Typing that was under way when the card appeared counts too.
        var pre = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000, lastInputBeforeOpenMs: 950)
        check(pre.handle(down(R), nowMs: 1650).decision == nil, "Return 700 ms after input that preceded the card does not approve")
        _ = pre.handle(up(R), nowMs: 1700)
        check(pre.handle(down(R), nowMs: 2000).decision == "allow", "Return a full second after that input approves")
        var pre2 = ReviewKeyTracker(risk: "medium", heldAtOpen: [], shownAtMs: 1000, lastInputBeforeOpenMs: -1e12)
        check(pre2.handle(down(R), nowMs: 1700).decision == "allow", "no earlier input: the 600 ms rule alone applies")

        // Where a Finder window is, from its items.
        check(FolderPolicy.commonParent([]) == nil, "no items, no folder")
        check(FolderPolicy.commonParent(["/Users/sam/Bench/a.txt", "/Users/sam/Bench/b.txt", "/Users/sam/Bench/Old"]) == "/Users/sam/Bench", "items share a folder")
        check(FolderPolicy.commonParent(["/Users/sam/Bench/a.txt"]) == "/Users/sam/Bench", "one item is enough")
        check(FolderPolicy.commonParent(["/Users/sam/Desktop/a", "/Users/sam/Desktop/b", "/Users/sam/Desktop/c", "/Volumes/Disk"]) == "/Users/sam/Desktop", "a stray item does not change the answer")
        check(FolderPolicy.commonParent(["/a/x", "/b/y", "/c/z"]) == nil, "search results from many folders give no folder")
        check(FolderPolicy.commonParent(["/Volumes", "/Applications"]) == nil, "items at the top level give no folder")
        check(FolderPolicy.commonParent(["/Users/sam/Bench/sub/../a.txt", "/Users/sam/Bench//b.txt"]) == "/Users/sam/Bench", "paths are standardised first")
        // which window to read: a sheet in front is the thing to read, Finder's desktop is not
        check(!WindowPolicy.passOver(focusedRole: "AXWindow", hasFocused: true), "a focused window is read")
        let page = CGRect(x: 340, y: 154, width: 1420, height: 813)
        check(ScrollPolicy.hidden(CGRect(x: 348, y: 154, width: 1409, height: 1), in: page) == "above", "a line on the page's top edge is scrolled out above")
        check(ScrollPolicy.hidden(CGRect(x: 348, y: 966, width: 1409, height: 1), in: page) == "below", "a line on its bottom edge is below")
        check(ScrollPolicy.hidden(CGRect(x: 348, y: 154, width: 1409, height: 18), in: page) == nil, "a heading partly in view is read")
        check(ScrollPolicy.hidden(CGRect(x: 348, y: 500, width: 1409, height: 1), in: page) == nil, "a rule drawn in the middle is read")
        check(!WindowPolicy.passOver(focusedRole: "AXSheet", hasFocused: true), "a Save sheet in front is read, not the window behind it")
        check(!WindowPolicy.passOver(focusedRole: "AXSystemDialog", hasFocused: true), "a system dialog in front is read")
        check(WindowPolicy.passOver(focusedRole: "AXScrollArea", hasFocused: true), "Finder's desktop is passed over for a real window")
        check(WindowPolicy.passOver(focusedRole: nil, hasFocused: false), "no focused window: take one from the list")
        check(!WindowPolicy.passOver(focusedRole: nil, hasFocused: true), "a focused window whose role cannot be read is left alone")
        // Finder's path bar: the one thing an empty folder's window says about where it is
        let bar = ["/", "/Users", "/Users/sam", "/Users/sam/scratch", "/Users/sam/scratch/Bench"]
        check(FolderPolicy.isChain(bar), "a path bar walks down one branch")
        check(!FolderPolicy.isChain(["/Users/sam/Bench/a.txt", "/Users/sam/Bench/b.txt"]), "a folder's items are not a path bar")
        check(!FolderPolicy.isChain(["/Users", "/Users/sam/scratch"]), "a skipped level is not a path bar")
        check(!FolderPolicy.isChain([]), "nothing is not a path bar")
        check(FolderPolicy.commonParent(bar) == nil, "the old rule could not place an empty folder from its path bar")
        check(FolderPolicy.folder(pathBar: bar, title: "Bench", items: []) == "/Users/sam/scratch/Bench", "empty folder: the path bar gives it")
        check(FolderPolicy.folder(pathBar: bar + ["/Users/sam/scratch/Bench/a.txt"], title: "Bench", lastIsFolder: false,
                                  items: ["/Users/sam/scratch/Bench/a.txt"]) == "/Users/sam/scratch/Bench", "a selected file ends the bar; the title names the folder")
        check(FolderPolicy.folder(pathBar: bar + ["/Users/sam/scratch/Bench/Old"], title: "Bench", items: []) == "/Users/sam/scratch/Bench",
              "a selected subfolder ends the bar; the title still names the window's folder")
        check(FolderPolicy.folder(pathBar: ["/", "/Users", "/Users/sam", "/Users/sam/Bench", "/Users/sam/Bench/Bench"], title: "Bench", items: [])
              == "/Users/sam/Bench/Bench", "two folders of one name: the deepest is the window's")
        check(FolderPolicy.folder(pathBar: ["/", "/Users", "/Users/sam", "/Users/sam/Documents"], names: ["Macintosh HD", "Users", "sam", "Dokumente"],
                                  title: "Dokumente", items: []) == "/Users/sam/Documents", "a localised name matches the title")
        check(FolderPolicy.folder(pathBar: bar, title: "Something else", items: []) == "/Users/sam/scratch/Bench", "no title match: the last folder")
        check(FolderPolicy.folder(pathBar: bar + ["/Users/sam/scratch/Bench/a.txt"], title: nil, lastIsFolder: false, items: [])
              == "/Users/sam/scratch/Bench", "no title: a file at the end means its parent")
        check(FolderPolicy.folder(pathBar: [], title: "Bench", items: ["/Users/sam/Bench/a.txt", "/Users/sam/Bench/b.txt"]) == "/Users/sam/Bench", "no bar: the items' folder")
        check(FolderPolicy.folder(pathBar: [], title: "Bench", items: []) == nil, "no bar and no items: unknown")

        let home = "/Users/sam"
        check(OpenPolicy.launchRefusal(resolved: "/Applications/TextEdit.app", alreadyRunning: false, home: home) == nil, "launch from /Applications allowed")
        check(OpenPolicy.launchRefusal(resolved: "/Users/sam/Applications/Tool.app", alreadyRunning: false, home: home) == nil, "launch from ~/Applications allowed")
        check(OpenPolicy.launchRefusal(resolved: "/Users/sam/Downloads/Evil.app", alreadyRunning: false, home: home) != nil, "launch from Downloads refused")
        check(OpenPolicy.launchRefusal(resolved: "/Volumes/Installer/Evil.app", alreadyRunning: false, home: home) != nil, "launch from a mounted image refused")
        check(OpenPolicy.launchRefusal(resolved: "/Users/sam/Downloads/Tool.app", alreadyRunning: true, home: home) == nil, "an already running app is only brought forward")

        check(SystemPromptPolicy.detect(nil) == SystemPromptPolicy.unreadable, "unreadable window list fails closed")
        check(SystemPromptPolicy.detect([]) == nil, "an empty but readable window list is no prompt")
        check(GatePolicy.preflightRefusal(stopped: false, tapAlive: true, systemPrompt: SystemPromptPolicy.detect(nil),
                                          idleMs: 5000, guardMs: 700, reviewOpen: false) == "system_prompt",
              "input is refused while the window list cannot be read")
    }

    private static func appNames() {
        let ok: [(String, String)] = [("TextEdit", "TextEdit"), ("textedit.app", "textedit"), (" Notes ", "Notes"), ("Google Chrome", "Google Chrome")]
        for (i, o) in ok { check(OpenPolicy.appName(i) == o, "app name '\(i)' -> '\(o)'") }
        for bad in ["../Evil", "a/b", "/Applications/TextEdit", "..", "x..y", ".hidden", "~/Evil", "a:b", "", "   ", ".app", "a\u{0}b",
                    "../Evil.app", " ../Evil.app ", String(repeating: "a", count: 101)] {
            check(OpenPolicy.appName(bad) == nil, "app name '\(bad.prefix(20))' refused")
        }
    }
    // MARK: menu commands

    private static func menuMatch() {
        typealias M = MenuPolicy.Match
        let file = ["New Finder Window", "New Folder", "Open", "Compress \"Logs\"", "Move to Trash", "Get Info…", "Duplicate"]
        check(FocusPolicy.isTextRole("AXTextField") && FocusPolicy.isTextRole("AXComboBox") && !FocusPolicy.isTextRole("AXRow")
              && !FocusPolicy.isTextRole(nil), "focus: which roles are text fields")
        check(FocusPolicy.addsKeyboardField(scope: "focused_window") && FocusPolicy.addsKeyboardField(scope: "frontmost_app")
              && !FocusPolicy.addsKeyboardField(scope: "menu_bar") && !FocusPolicy.addsKeyboardField(scope: "all"), "focus: scopes that add the keyboard field")
        check(FocusPolicy.menuOwnerIsInFront(frontIsRegular: false, frontHasWindow: false, front: 10, menuOwner: 20, menuOwnerIsRegular: true)
              && !FocusPolicy.menuOwnerIsInFront(frontIsRegular: true, frontHasWindow: false, front: 10, menuOwner: 20, menuOwnerIsRegular: true)
              && !FocusPolicy.menuOwnerIsInFront(frontIsRegular: false, frontHasWindow: true, front: 10, menuOwner: 20, menuOwnerIsRegular: true)
              && !FocusPolicy.menuOwnerIsInFront(frontIsRegular: false, frontHasWindow: false, front: 10, menuOwner: 10, menuOwnerIsRegular: true)
              && !FocusPolicy.menuOwnerIsInFront(frontIsRegular: false, frontHasWindow: false, front: 10, menuOwner: 0, menuOwnerIsRegular: true)
              && !FocusPolicy.menuOwnerIsInFront(frontIsRegular: false, frontHasWindow: false, front: 10, menuOwner: 20, menuOwnerIsRegular: false),
              "focus: a windowless background helper reported in front gives way to the app that owns the menu bar")
        check(FocusPolicy.looksAtKeyboardApp(front: 10, keyboard: 20, own: 30, hasWindow: true)
              && !FocusPolicy.looksAtKeyboardApp(front: 10, keyboard: 10, own: 30, hasWindow: true)
              && !FocusPolicy.looksAtKeyboardApp(front: 10, keyboard: 30, own: 30, hasWindow: true)
              && !FocusPolicy.looksAtKeyboardApp(front: 10, keyboard: 20, own: 30, hasWindow: false)
              && !FocusPolicy.looksAtKeyboardApp(front: 10, keyboard: 0, own: 30, hasWindow: true),
              "focus: a panel with the keyboard is looked at, the app in front and the helper itself are not")
        let doc = "Launch notes\nThe colour is final. Colour tokens next.\nLaunch review \u{1F680} soon"
        check(TextFind.ranges(of: "Launch notes", in: doc) == [NSRange(location: 0, length: 12)], "text: found once")
        check(TextFind.ranges(of: "Launch", in: doc).count == 2, "text: every exact match")
        check(TextFind.ranges(of: "colour", in: doc) == [NSRange(location: 17, length: 6)], "text: exact case wins over the other spelling")
        check(TextFind.ranges(of: "COLOUR", in: doc).count == 2, "text: ignoring case only when the exact text is absent")
        check(TextFind.ranges(of: "soon", in: doc) == [NSRange(location: 71, length: 4)], "text: ranges count UTF-16 units past an emoji")
        check(TextFind.ranges(of: "absent", in: doc).isEmpty, "text: not there")
        check(TextFind.ranges(of: "aa", in: "aaaa").count == 2, "text: matches do not overlap")
        check(MenuPolicy.match(want: "New Folder", titles: file, last: true) == M.one(1), "menu: exact")
        check(MenuPolicy.match(want: "new folder", titles: file, last: true) == M.one(1), "menu: case-insensitive")
        check(MenuPolicy.match(want: "  Duplicate ", titles: file, last: true) == M.one(6), "menu: surrounding whitespace")
        check(MenuPolicy.match(want: "Get Info", titles: file, last: true) == M.one(5), "menu: wanted text without the ellipsis")
        check(MenuPolicy.match(want: "Get Info...", titles: file, last: true) == M.one(5), "menu: three dots for the ellipsis")
        check(MenuPolicy.match(want: "get info…", titles: file, last: true) == M.one(5), "menu: ellipsis and case")
        check(MenuPolicy.match(want: "Save As", titles: ["Save", "Save As..."], last: true) == M.one(1), "menu: title with three dots")
        check(MenuPolicy.match(want: "Save", titles: ["Save", "Save As…"], last: true) == M.one(0), "menu: exact wins over a longer title")
        check(MenuPolicy.match(want: "Compress", titles: file, last: true) == M.one(3), "menu: prefix with a quoted name")
        check(MenuPolicy.match(want: "compress", titles: file, last: true) == M.one(3), "menu: prefix, any case")
        check(MenuPolicy.match(want: "Compress", titles: file, last: false) == M.none, "menu: no prefix match for a menu (not the last element)")
        check(MenuPolicy.match(want: "Move", titles: file, last: true) == M.one(4), "menu: a single prefix match is taken")
        check(MenuPolicy.match(want: "Move", titles: file + ["Move Window to Left"], last: true)
              == M.ambiguous(["Move to Trash", "Move Window to Left"]), "menu: two prefix matches are ambiguous")
        check(MenuPolicy.match(want: "Mov", titles: file, last: true) == M.none, "menu: prefix needs a whole word")
        check(MenuPolicy.match(want: "Open", titles: ["Open", "Open"], last: true) == M.ambiguous(["Open", "Open"]), "menu: two exact titles are ambiguous")
        check(MenuPolicy.match(want: "open", titles: ["Open…", "OPEN"], last: true) == M.ambiguous(["Open…", "OPEN"]), "menu: two loose matches are ambiguous")
        check(MenuPolicy.match(want: "Open", titles: ["Open", "open…"], last: true) == M.one(0), "menu: one exact beats a loose match")
        check(MenuPolicy.match(want: "Print", titles: file, last: true) == M.none, "menu: none")
        check(MenuPolicy.match(want: "", titles: ["", "Open"], last: true) == M.none, "menu: empty want matches no separator")
        check(MenuPolicy.match(want: "…", titles: ["…", "Open"], last: true) == M.one(0), "menu: a bare ellipsis title matches exactly")
        check(MenuPolicy.match(want: "Edit", titles: ["Apple", "Finder", "File", "Edit", "View"], last: false) == M.one(3), "menu: menu bar title")
        check(MenuPolicy.match(want: "Fil", titles: ["File", "Edit"], last: false) == M.none, "menu: no partial menu bar title")

        check(MenuPolicy.primary(modifiers: [0, 4, 2]) == 0, "menu: the primary of an item and its alternates")
        check(MenuPolicy.primary(modifiers: [10, 8]) == 1, "menu: no-command items: the one without option is primary")
        check(MenuPolicy.primary(modifiers: [nil, 2]) == 0, "menu: a missing modifier set counts as none")
        check(MenuPolicy.primary(modifiers: [2, 4]) == nil, "menu: a tie has no primary")
        check(MenuPolicy.primary(modifiers: []) == nil, "menu: no items, no primary")

        check(MenuPolicy.match(want: "New Folder", titles: file, last: true, exact: true) == M.one(1), "menu exact: equal title")
        check(MenuPolicy.match(want: "new folder", titles: file, last: true, exact: true) == M.none, "menu exact: no case folding")
        check(MenuPolicy.match(want: "Get Info", titles: file, last: true, exact: true) == M.none, "menu exact: no ellipsis trimming")
        check(MenuPolicy.match(want: " Duplicate", titles: file, last: true, exact: true) == M.none, "menu exact: no whitespace trimming")
        check(MenuPolicy.match(want: "Compress", titles: file, last: true, exact: true) == M.none, "menu exact: no prefix match")
        check(MenuPolicy.match(want: "Compress \"Logs\"", titles: file, last: true, exact: true) == M.one(3), "menu exact: the real quoted title")
        check(MenuPolicy.match(want: "Open", titles: ["Open", "Open"], last: true, exact: true) == M.ambiguous(["Open", "Open"]), "menu exact: copies still ambiguous to the matcher")
        check(MenuPolicy.listText(["A", "B"]) == "A, B", "menu: candidate list text")
        check(MenuPolicy.listText([]) == "(nothing)", "menu: empty candidate list text")
        let long = MenuPolicy.listText(Array(repeating: "Twenty characters xx", count: 60))
        check(long.count <= 640 && long.hasSuffix("more)"), "menu: candidate list text is capped")

        let keys = Set(Keys.named.keys)
        func sc(_ c: String?, _ m: Int?, _ vk: Int? = nil, _ g: Int? = nil) -> String? {
            MenuPolicy.shortcut(char: c, modifiers: m, virtualKey: vk, glyph: g, knownKeys: keys)
        }
        check(sc("N", 0) == "cmd+n", "shortcut: cmd+n")
        check(sc("N", 1) == "cmd+shift+n", "shortcut: cmd+shift+n")
        check(sc("I", 2) == "cmd+alt+i", "shortcut: option")
        check(sc("F", 4 | 2) == "cmd+ctrl+alt+f", "shortcut: control and option")
        check(sc("F", 8 | 4) == "ctrl+f", "shortcut: no command")
        check(sc(nil, 0) == nil, "shortcut: none")
        check(sc("", 0, 0) == nil, "shortcut: an unset virtual key 0 is not 'a'")
        check(sc(nil, 0, 51) == "cmd+delete", "shortcut: virtual key delete")
        check(sc("\u{8}", 0) == "cmd+delete", "shortcut: backspace character")
        check(sc(nil, 0, nil, 0x17) == "cmd+delete", "shortcut: delete glyph")
        check(sc("\u{F700}", 2) == "cmd+alt+up", "shortcut: arrow function key")
        check(sc("?", 0) == "cmd+shift+/", "shortcut: shifted character")
        check(sc("+", 0) == "cmd+plus", "shortcut: plus")
        check(sc(",", 0) == "cmd+,", "shortcut: comma")
        check(sc("€", 0) == nil, "shortcut: a key that cannot be named is omitted")
        for combo in ["cmd+n", "cmd+shift+n", "cmd+ctrl+alt+f", "ctrl+f", "cmd+delete", "cmd+alt+up", "cmd+shift+/", "cmd+plus", "cmd+,"] {
            check((try? Keys.parse(combo)) != nil, "shortcut '\(combo)' parses as a key combo")
        }
    }

    // MARK: text styles

    private static func textStyles() {
        typealias S = TextStyles.Span
        func body(_ t: String) -> S { S(text: t, fontName: "Helvetica", size: 12) }
        func bold(_ t: String, _ z: Double = 12) -> S { S(text: t, fontName: "Helvetica-Bold", size: z) }
        func show(_ r: [JSON]) -> String {
            guard let d = try? JSONSerialization.data(withJSONObject: r, options: [.sortedKeys]) else { return "?" }
            return String(decoding: d, as: UTF8.self)
        }

        var r = TextStyles.runs([body("Kitchen rota\n"), body("Mon: Ana\nTue: Ben\n")])
        check(r.runs.isEmpty && !r.more, "styles: all plain gives nothing")
        check(TextStyles.runs([]).runs.isEmpty, "styles: no spans gives nothing")

        r = TextStyles.runs([bold("Kitchen rota\n"), body("Mon: Ana\nTue: Ben\nWed: Cy\n")])
        check(show(r.runs) == #"[{"at":0,"bold":true,"text":"Kitchen rota"}]"#, "styles: one bold heading (\(show(r.runs)))")

        r = TextStyles.runs([bold("All of it\nis bold")])
        check(show(r.runs) == #"[{"at":0,"bold":true,"text":"All of it\nis bold"}]"#, "styles: whole text bold is one run, newline kept")
        let longBold = String(repeating: "word ", count: 80)
        r = TextStyles.runs([bold(longBold)])
        if let t = r.runs.first?["text"] as? String {
            check(r.runs.count == 1 && t.count == 160 && t.hasSuffix("\u{2026}"), "styles: run text cut to 160 characters")
        } else { check(false, "styles: run text cut to 160 characters") }

        r = TextStyles.runs([body("Intro line here\n"), S(text: "New door badges", fontName: "Helvetica", size: 18),
                             body("\nThey arrive on Friday.\n")])
        check(show(r.runs) == #"[{"at":16,"size":18,"text":"New door badges"}]"#, "styles: heading marked by size only (\(show(r.runs)))")
        r = TextStyles.runs([body("Some text "), S(text: "a bit", fontName: "Helvetica", size: 12.5), body(" more")])
        check(r.runs.isEmpty, "styles: a size within 1 pt of the body is plain")

        r = TextStyles.runs([bold("Kitchen"), body(" "), bold("rota"), body("\nbody text that is long enough\n")])
        check(show(r.runs) == #"[{"at":0,"bold":true,"text":"Kitchen rota"}]"#, "styles: merge across a whitespace gap (\(show(r.runs)))")
        r = TextStyles.runs([bold("Kitchen"), bold("rota"), body("\nplain body text\n")])
        check(show(r.runs) == #"[{"at":0,"bold":true,"text":"Kitchenrota"}]"#, "styles: adjacent runs of one style merge")

        r = TextStyles.runs([body("plain text one "), bold("  \n "), body("plain text two "),
                             S(text: "\t", fontName: "Helvetica", size: 12, underline: true), body("end")])
        check(r.runs.isEmpty, "styles: whitespace-only runs dropped (\(show(r.runs)))")
        r = TextStyles.runs([bold("Title"), body("  "), S(text: "Sub", fontName: "Helvetica-Oblique", size: 12), body(" and the rest of it")])
        check(show(r.runs) == #"[{"at":0,"bold":true,"text":"Title"},{"at":7,"italic":true,"text":"Sub"}]"#,
              "styles: a gap before another style is not joined (\(show(r.runs)))")

        var many: [S] = []
        for i in 0..<45 { many.append(bold("H\(i)")); many.append(body(" plain words between headings ")) }
        r = TextStyles.runs(many)
        check(r.runs.count == 40 && r.more && (r.runs.last?["text"] as? String) == "H39", "styles: at most 40 runs, then styles_more")
        many = []
        for i in 0..<40 { many.append(bold("H\(i)")); many.append(body(" plain words between headings ")) }
        r = TextStyles.runs(many)
        check(r.runs.count == 40 && !r.more, "styles: exactly 40 runs is not cut")

        r = TextStyles.runs([body("Party \u{1F389} plan\n"), bold("Food"), body("\nbring snacks\n")])
        check(show(r.runs) == #"[{"at":14,"bold":true,"text":"Food"}]"#, "styles: offsets count UTF-16 past an emoji (\(show(r.runs)))")

        r = TextStyles.runs([body("a "), S(text: "under", fontName: "Helvetica", size: 12, underline: true),
                             body(" b "), S(text: "gone", fontName: "Helvetica", size: 12, strike: true),
                             body(" c "), S(text: "both", fontName: "Avenir-HeavyOblique", size: 12), body(" end of the line")])
        check(show(r.runs) == #"[{"at":2,"text":"under","underline":true},{"at":10,"strike":true,"text":"gone"},{"at":17,"bold":true,"italic":true,"text":"both"}]"#,
              "styles: underline, strike, heavy oblique (\(show(r.runs)))")
        check(TextStyles.isBold("Helvetica Neue Semibold") && TextStyles.isBold("Arial-BLACK") && TextStyles.isBold("Futura-DemiBold")
              && !TextStyles.isBold("Helvetica") && TextStyles.isItalic("Times-Italic") && !TextStyles.isItalic("Times-Roman"),
              "styles: bold and italic from the font name")
    }
}
