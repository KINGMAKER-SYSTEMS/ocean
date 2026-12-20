// deskd-testpost: posts UNTAGGED events so deskd's tap treats them as a
// foreign source (the user, or another assistant). Test use only.
//
//   deskd-testpost [--delay-ms N] [--tap hid|session] [--state hid|combined|private] COMMAND
//   COMMAND: nudge            mouse move by +2 pt then back
//            click X Y        left click at X,Y
//            key-a | key-return | key-escape
//            key-return-repeat   Return key-down flagged as auto-repeat, then key-up
//            hotkey           ctrl+option+cmd+.
//            esc3             three Escapes 80 ms apart
// Prints {"posted_ts": <unix seconds of the first posted event>, "pid": N}.
import Foundation
import CoreGraphics

var delayMs = 0.0
var tapLoc: CGEventTapLocation = .cghidEventTap
var stateID: CGEventSourceStateID = .hidSystemState
var rest: [String] = []
var it = CommandLine.arguments.dropFirst().makeIterator()
while let a = it.next() {
    switch a {
    case "--delay-ms": delayMs = Double(it.next() ?? "0") ?? 0
    case "--tap": tapLoc = (it.next() == "session") ? .cgSessionEventTap : .cghidEventTap
    case "--state":
        switch it.next() {
        case "combined": stateID = .combinedSessionState
        case "private": stateID = .privateState
        default: stateID = .hidSystemState
        }
    default: rest.append(a)
    }
}
guard let cmd = rest.first else {
    FileHandle.standardError.write(Data("usage: deskd-testpost [--delay-ms N] [--tap hid|session] [--state S] nudge|click X Y|key-a|key-return|key-escape|key-return-repeat|hotkey|esc3\n".utf8))
    exit(2)
}
let src = CGEventSource(stateID: stateID)
var firstTs: Double = 0
var downTs: Double = 0

func post(_ e: CGEvent?) {
    guard let e = e else { return }
    let t = Date().timeIntervalSince1970
    if firstTs == 0 { firstTs = t }
    if e.type == .leftMouseDown || (e.type == .keyDown && downTs == 0) { downTs = t }
    e.post(tap: tapLoc)
}

func key(_ code: CGKeyCode, flags: CGEventFlags = []) {
    let d = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: true)
    d?.flags = flags
    post(d)
    usleep(10_000)
    let u = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: false)
    u?.flags = flags
    post(u)
}

if delayMs > 0 { usleep(useconds_t(delayMs * 1000)) }
let here = CGEvent(source: nil)?.location ?? .zero

switch cmd {
case "nudge":
    post(CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: CGPoint(x: here.x + 2, y: here.y), mouseButton: .left))
    usleep(15_000)
    post(CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: here, mouseButton: .left))
case "click":
    guard rest.count >= 3, let x = Double(rest[1]), let y = Double(rest[2]) else { exit(2) }
    let p = CGPoint(x: x, y: y)
    post(CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: p, mouseButton: .left))
    usleep(20_000)
    post(CGEvent(mouseEventSource: src, mouseType: .leftMouseDown, mouseCursorPosition: p, mouseButton: .left))
    usleep(20_000)
    post(CGEvent(mouseEventSource: src, mouseType: .leftMouseUp, mouseCursorPosition: p, mouseButton: .left))
case "key-a": key(0)
case "key-return": key(36)
case "key-escape": key(53)
case "key-return-repeat":
    let d = CGEvent(keyboardEventSource: src, virtualKey: 36, keyDown: true)
    d?.setIntegerValueField(.keyboardEventAutorepeat, value: 1)
    post(d)
    usleep(10_000)
    post(CGEvent(keyboardEventSource: src, virtualKey: 36, keyDown: false))
case "hotkey":
    key(47, flags: [.maskControl, .maskAlternate, .maskCommand])
case "esc3":
    for i in 0..<3 {
        key(53)
        if i < 2 { usleep(80_000) }
    }
default:
    exit(2)
}
print("{\"posted_ts\": \(firstTs), \"down_ts\": \(downTs), \"pid\": \(getpid())}")
