// AppKit app for `scripts/macos-e2e.sh`, the counterpart of
// `tests/linux/gtk_fixture.py`. Swift because it comes with the system's own
// compiler and AppKit needs no other toolkit.
//
//     fixture STATUS_FILE COLOR X Y [floating]
//     fixture escape
//     fixture layout ID
//
// One window of one colour with a "Name" field, a password field prefilled with
// a secret, a "Press me" button and a counter. Its state is written to
// STATUS_FILE as JSON, so the test can check what the client did without reading
// the screen. The password is never written out.
//
// `escape` presses Esc twice the way a person would: without the agent's tag.
// `layout` switches the keyboard layout and prints the one before.

import AppKit
import Carbon

let args = CommandLine.arguments

if args.count == 2, args[1] == "escape" {
    for down in [true, false, true, false] {
        CGEvent(keyboardEventSource: nil, virtualKey: 53, keyDown: down)!.post(tap: .cghidEventTap)
        usleep(50_000)
    }
    exit(0)
}

if args.count == 3, args[1] == "layout" {
    let now = TISCopyCurrentKeyboardLayoutInputSource().takeRetainedValue()
    let id = TISGetInputSourceProperty(now, kTISPropertyInputSourceID)!
    print(Unmanaged<CFString>.fromOpaque(id).takeUnretainedValue(), terminator: "")
    let wanted = [kTISPropertyInputSourceID as String: args[2]] as CFDictionary
    let found = TISCreateInputSourceList(wanted, true).takeRetainedValue() as! [TISInputSource]
    guard let source = found.first, TISEnableInputSource(source) == 0, TISSelectInputSource(source) == 0 else { exit(1) }
    usleep(300_000)
    exit(0)
}

final class Fixture: NSObject {
    let status = URL(fileURLWithPath: args[1])
    let window = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
        // No close button: it is as red as the other window.
        styleMask: .titled, backing: .buffered, defer: false)
    let name = NSTextField(string: "")
    let password = NSSecureTextField(string: "hunter2-not-for-the-model")
    let button = NSButton(title: "Press me", target: nil, action: nil)
    let counter = NSTextField(labelWithString: "Pressed 0")
    var pressed = 0
    var saved = Data()

    @objc func press() {
        pressed += 1
        counter.stringValue = "Pressed \(pressed)"
    }

    /// Every change, whichever way it came: not all of them send a notification.
    func save() {
        let top = NSScreen.screens[0].frame.height
        let at = window.convertToScreen(button.convert(button.bounds, to: nil))
        let state: [String: Any] = [
            "pid": getpid(), "pressed": pressed, "name": name.stringValue,
            "front": NSApp.isActive,
            "button": [at.minX + 12, top - at.midY],
        ]
        let data = try! JSONSerialization.data(withJSONObject: state, options: .sortedKeys)
        if data != saved {
            try! data.write(to: status, options: .atomic)
            saved = data
        }
    }

    func start() {
        let red = args[2] == "red"
        window.title = "Fixture"
        window.backgroundColor = red
            ? NSColor(srgbRed: 0.88, green: 0.13, blue: 0.13, alpha: 1)
            : NSColor(srgbRed: 0.13, green: 0.31, blue: 0.8, alpha: 1)
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        if args.count > 5 { window.level = .floating }
        name.setAccessibilityTitle("Name")
        password.setAccessibilityTitle("Password")
        button.target = self
        button.action = #selector(press)
        for (i, view) in [name, password, button, counter].enumerated() {
            view.frame = NSRect(x: 16, y: 240 - i * 50, width: 368, height: 28)
            window.contentView!.addSubview(view)
        }
        window.initialFirstResponder = name
        let top = NSScreen.screens[0].frame.height
        window.setFrameTopLeftPoint(NSPoint(x: Double(args[3])!, y: top - Double(args[4])!))
        window.makeKeyAndOrderFront(nil)

        // Shortcuts such as cmd+a come from the menu.
        let bar = NSMenu()
        for title in ["App", "Edit"] {
            let item = NSMenuItem()
            item.submenu = NSMenu(title: title)
            bar.addItem(item)
        }
        bar.items[1].submenu!.addItem(
            withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        NSApp.mainMenu = bar
        NSApp.activate(ignoringOtherApps: true)
        Timer.scheduledTimer(withTimeInterval: 0.03, repeats: true) { _ in self.save() }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let fixture = Fixture()
DispatchQueue.main.async { fixture.start() }
app.run()
