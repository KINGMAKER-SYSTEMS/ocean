// deskd-fixture: a disposable AppKit window with known controls. Every event
// it receives is appended as one JSON line to the log given by --log, so
// tests can assert exactly what deskd did. All input tests target only this.
import AppKit

var logPath = "/dev/null"
var hidden = false   // --hidden: fully transparent and click-through (AX only)
var args = CommandLine.arguments.dropFirst().makeIterator()
while let a = args.next() {
    switch a {
    case "--log": logPath = args.next() ?? logPath
    case "--hidden": hidden = true
    default: break
    }
}

let logFD: Int32 = open(logPath, O_WRONLY | O_APPEND | O_CREAT, 0o600)

func log(_ obj: [String: Any]) {
    var o = obj
    o["ts"] = Date().timeIntervalSince1970
    guard let d = try? JSONSerialization.data(withJSONObject: o), logFD >= 0 else { return }
    var line = d
    line.append(0x0A)
    line.withUnsafeBytes { raw in
        if let b = raw.baseAddress { _ = write(logFD, b, raw.count) }
    }
}

/// Buttons that act on the first click even though the panel never becomes key.
final class FirstMouseButton: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

final class Pad: NSView {
    override var isFlipped: Bool { true }
    override func draw(_ r: NSRect) {
        NSColor(calibratedWhite: 0.9, alpha: 1).setFill()
        bounds.fill()
        NSColor.gray.setStroke()
        NSBezierPath(rect: bounds.insetBy(dx: 0.5, dy: 0.5)).stroke()
    }
    private func g() -> [Double] {
        let p = NSEvent.mouseLocation
        let top = NSScreen.screens.first?.frame.maxY ?? 0
        return [Double(p.x), Double(top - p.y)]
    }
    override func mouseDown(with e: NSEvent) { log(["kind": "pad_down", "at": g()]) }
    override func mouseDragged(with e: NSEvent) { log(["kind": "pad_drag", "at": g()]) }
    override func mouseUp(with e: NSEvent) { log(["kind": "pad_up", "at": g()]) }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

/// Never key, never main, never activates: the fixture must not take focus
/// from whatever the person at this Mac is using.
final class FixturePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

final class Controller: NSObject, NSApplicationDelegate, NSTextFieldDelegate, NSTableViewDataSource, NSTableViewDelegate {
    var window: NSWindow?
    let field = NSTextField(frame: .zero)
    let scroll = NSScrollView(frame: .zero)
    var controls: [String: NSView] = [:]
    var lastScrollY: CGFloat = -1

    func applicationDidFinishLaunching(_ n: Notification) {
        // Small, parked in the bottom-left corner of the main display.
        let w: CGFloat = 360, h: CGFloat = 300
        let vf = NSScreen.screens.first?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1920, height: 1080)
        let win = FixturePanel(contentRect: NSRect(x: vf.minX + 8, y: vf.minY + 8, width: w, height: h),
                               styleMask: [.titled, .nonactivatingPanel, .utilityWindow], backing: .buffered, defer: false)
        window = win
        win.title = "deskd fixture"
        win.isReleasedWhenClosed = false
        win.hidesOnDeactivate = false
        win.becomesKeyOnlyIfNeeded = true
        if hidden {
            win.alphaValue = 0
            win.ignoresMouseEvents = true
        }
        let v = NSView(frame: NSRect(x: 0, y: 0, width: w, height: h))
        win.contentView = v

        let alpha = FirstMouseButton(title: "Alpha", target: self, action: #selector(press(_:)))
        alpha.frame = NSRect(x: 10, y: h - 42, width: 90, height: 32)
        alpha.identifier = NSUserInterfaceItemIdentifier("alpha")
        let beta = FirstMouseButton(title: "Beta", target: self, action: #selector(press(_:)))
        beta.frame = NSRect(x: 105, y: h - 42, width: 90, height: 32)
        beta.identifier = NSUserInterfaceItemIdentifier("beta")
        let check = FirstMouseButton(checkboxWithTitle: "Check me", target: self, action: #selector(toggled(_:)))
        check.frame = NSRect(x: 205, y: h - 38, width: 140, height: 24)
        check.identifier = NSUserInterfaceItemIdentifier("check")
        field.frame = NSRect(x: 10, y: h - 76, width: 340, height: 26)
        field.placeholderString = "Type here"
        field.delegate = self
        field.identifier = NSUserInterfaceItemIdentifier("field")

        let table = NSTableView(frame: .zero)
        let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("c"))
        col.title = "Rows"
        col.width = 150
        table.addTableColumn(col)
        table.dataSource = self
        table.delegate = self
        table.rowHeight = 20
        scroll.frame = NSRect(x: 10, y: 10, width: 165, height: 200)
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.identifier = NSUserInterfaceItemIdentifier("list")
        scroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled(_:)), name: NSView.boundsDidChangeNotification, object: scroll.contentView)

        let pad = Pad(frame: NSRect(x: 185, y: 10, width: 165, height: 200))
        pad.identifier = NSUserInterfaceItemIdentifier("pad")

        for c in [alpha, beta, check, field, scroll, pad] as [NSView] {
            v.addSubview(c)
            if let id = c.identifier?.rawValue { controls[id] = c }
        }
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .keyDown]) { e in
            let tagged = (e.cgEvent?.getIntegerValueField(.eventSourceUserData) ?? 0) != 0
            if e.type == .leftMouseDown {
                log(["kind": "mouse_down", "tagged": tagged])
            } else {
                log(["kind": "key_down", "chars": e.characters ?? "", "code": Int(e.keyCode),
                     "mods": Int(e.modifierFlags.intersection(.deviceIndependentFlagsMask).rawValue), "tagged": tagged])
            }
            return e
        }
        win.orderFrontRegardless()   // shown without activating or taking focus
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.ready() }
    }

    func globalFrame(_ v: NSView) -> [Double] {
        guard let win = window else { return [] }
        let r = win.convertToScreen(v.convert(v.bounds, to: nil))
        let top = NSScreen.screens.first?.frame.maxY ?? 0
        return [Double(r.minX), Double(top - r.maxY), Double(r.width), Double(r.height)]
    }

    func ready() {
        guard let win = window else { return }
        var frames: [String: [Double]] = [:]
        for (k, v) in controls { frames[k] = globalFrame(v) }
        let top = NSScreen.screens.first?.frame.maxY ?? 0
        let wf = win.frame
        log(["kind": "ready", "hidden": hidden, "pid": Int(getpid()), "window": [Double(wf.minX), Double(top - wf.maxY), Double(wf.width), Double(wf.height)],
             "controls": frames, "row_height": 20])
    }

    @objc func press(_ b: NSButton) { log(["kind": "click", "control": b.identifier?.rawValue ?? "?"]) }
    @objc func toggled(_ b: NSButton) { log(["kind": "toggle", "control": "check", "on": b.state == .on]) }
    @objc func scrolled(_ n: Notification) {
        let y = scroll.contentView.bounds.origin.y
        if abs(y - lastScrollY) >= 1 {
            lastScrollY = y
            log(["kind": "scroll", "control": "list", "offset": Double(y)])
        }
    }
    func controlTextDidChange(_ n: Notification) { log(["kind": "text", "control": "field", "value": field.stringValue]) }

    func numberOfRows(in t: NSTableView) -> Int { 200 }
    func tableView(_ t: NSTableView, viewFor c: NSTableColumn?, row: Int) -> NSView? {
        NSTextField(labelWithString: "Row \(row)")
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ s: NSApplication) -> Bool { true }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)   // no Dock icon, no menu bar takeover
let ctl = Controller()
app.delegate = ctl
signal(SIGTERM) { _ in exit(0) }
// SIGUSR1: block the main thread for 6 s, like a hung app or one stuck in a
// modal panel service, so deskd's accessibility time limits can be tested.
signal(SIGUSR1, SIG_IGN)
let hangSource = DispatchSource.makeSignalSource(signal: SIGUSR1, queue: .global())
hangSource.setEventHandler {
    DispatchQueue.main.async {
        log(["kind": "hang_start"])
        Thread.sleep(forTimeInterval: 6)
        log(["kind": "hang_end"])
    }
}
hangSource.resume()
app.run()
