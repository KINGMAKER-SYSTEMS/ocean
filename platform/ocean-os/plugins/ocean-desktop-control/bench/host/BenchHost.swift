// BenchHost: one ordinary titled window hosting a WKWebView, for the synthetic
// invariants suite only. Nobody's real browser or profile is involved (the web
// view uses a non-persistent data store).
//
//   BenchHost --url URL [--frame x,y,w,h] [--title T] [--no-activate] [--floating]
//
// --frame is the outer window frame in global top-left points (the CGEvent /
// Accessibility space). stdin takes line commands: `load <url>`, `activate`,
// `info`, `quit`. stdout carries JSON lines: ready, loaded, nav_error, info.
import AppKit
import WebKit

setvbuf(stdout, nil, _IOLBF, 0)

func emit(_ obj: [String: Any]) {
    if let d = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]),
       let s = String(data: d, encoding: .utf8) { print(s) }
}

final class Host: NSObject, NSApplicationDelegate, WKNavigationDelegate, NSWindowDelegate {
    var window: NSWindow!
    var web: WKWebView!
    var url = "about:blank"
    var frame = CGRect(x: 80, y: 60, width: 1280, height: 820)
    var title = "Bench"
    var activate = true
    var floating = false

    func parseArgs() {
        var a = Array(CommandLine.arguments.dropFirst())
        while !a.isEmpty {
            let k = a.removeFirst()
            switch k {
            case "--url": url = a.isEmpty ? url : a.removeFirst()
            case "--title": title = a.isEmpty ? title : a.removeFirst()
            case "--no-activate": activate = false
            case "--floating": floating = true
            case "--frame":
                let p = (a.isEmpty ? "" : a.removeFirst()).split(separator: ",").compactMap { Double($0) }
                if p.count == 4 { frame = CGRect(x: p[0], y: p[1], width: p[2], height: p[3]) }
            default: break
            }
        }
    }

    func applicationDidFinishLaunching(_ n: Notification) {
        parseArgs()
        buildMenu()
        let screenH = NSScreen.screens.first?.frame.height ?? 1080
        // Convert the top-left global frame to AppKit's bottom-left space.
        let r = NSRect(x: frame.minX, y: screenH - frame.minY - frame.height, width: frame.width, height: frame.height)
        window = NSWindow(contentRect: r, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        window.setFrame(r, display: false)
        window.title = title
        if floating {
            // Prompter: stays above other apps' windows and never takes focus by itself.
            window.level = .floating
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.hidesOnDeactivate = false
        }
        window.delegate = self
        window.isReleasedWhenClosed = false
        let cfg = WKWebViewConfiguration()
        cfg.websiteDataStore = .nonPersistent()
        web = WKWebView(frame: window.contentView!.bounds, configuration: cfg)
        web.autoresizingMask = [.width, .height]
        web.navigationDelegate = self
        web.isInspectable = true
        window.contentView!.addSubview(web)
        window.makeKeyAndOrderFront(nil)
        if activate { NSApp.activate(ignoringOtherApps: true) }
        load(url)
        emit(["event": "ready", "info": info()])
        readStdin()
    }

    func buildMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem(); main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "Quit Bench Host", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        let editItem = NSMenuItem(); main.addItem(editItem)
        let edit = NSMenu(title: "Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = edit
        NSApp.mainMenu = main
    }

    func load(_ s: String) {
        guard let u = URL(string: s) else { emit(["event": "nav_error", "message": "bad url"]); return }
        web.load(URLRequest(url: u))
    }

    func info() -> [String: Any] {
        let screenH = NSScreen.screens.first?.frame.height ?? 1080
        let wf = window.frame
        let wv = window.convertToScreen(web.convert(web.bounds, to: nil))
        return ["pid": Int(ProcessInfo.processInfo.processIdentifier),
                "window": [wf.minX, screenH - wf.maxY, wf.width, wf.height],
                "content": [wv.minX, screenH - wv.maxY, wv.width, wv.height]]
    }

    func readStdin() {
        Thread.detachNewThread {
            while let line = readLine() {
                let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
                DispatchQueue.main.async {
                    switch parts.first ?? "" {
                    case "load": self.load(parts.count > 1 ? parts[1] : "about:blank")
                    case "activate": self.window.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
                    case "info": emit(["event": "info", "info": self.info()])
                    case "quit": NSApp.terminate(nil)
                    default: emit(["event": "error", "message": "unknown command"])
                    }
                }
            }
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
    }

    func webView(_ w: WKWebView, didFinish nav: WKNavigation!) {
        emit(["event": "loaded", "url": w.url?.absoluteString ?? "", "title": w.title ?? ""])
    }
    func webView(_ w: WKWebView, didFail nav: WKNavigation!, withError e: Error) {
        emit(["event": "nav_error", "message": e.localizedDescription])
    }
    func webView(_ w: WKWebView, didFailProvisionalNavigation nav: WKNavigation!, withError e: Error) {
        emit(["event": "nav_error", "message": e.localizedDescription])
    }
    func windowWillClose(_ n: Notification) { NSApp.terminate(nil) }
}

let app = NSApplication.shared
let host = Host()
app.delegate = host
app.setActivationPolicy(.regular)
app.run()
