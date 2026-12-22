import Foundation
import AppKit
import AVFoundation
import Darwin

/// Shutdown: release everything, hide the overlay, stop audio, clean the cache.
enum Lifecycle {
    private static let lock = NSLock()
    private static var done = false
    static var socketServer: SocketServer?

    static func shutdown(_ code: Int32, why: String) -> Never {
        lock.lock()
        if done {
            lock.unlock()
            exit(code)
        }
        done = true
        lock.unlock()
        dlog("shutting down: \(why)")
        InputGate.shared.releaseAll()
        Speaker.shared.stopNow()
        AX.withdrawFullTrees()
        _ = Listener.shared.stop()
        _ = Watcher.shared.stop()
        if Thread.isMainThread {
            Overlay.hideAll()
        } else {
            // Do not hang forever if main is wedged.
            let sem = DispatchSemaphore(value: 0)
            DispatchQueue.main.async {
                Overlay.hideAll()
                sem.signal()
            }
            _ = sem.wait(timeout: .now() + 1.5)
        }
        socketServer?.cleanup()
        Cache.removeAll()
        exit(code)
    }
}

// Best-effort release on fatal signals: never leave a button or key held.
private func installCrashHandlers() {
    for sig in [SIGSEGV, SIGBUS, SIGILL, SIGTRAP, SIGABRT, SIGFPE] {
        signal(sig) { s in
            InputGate.shared.releaseAll()
            signal(s, SIG_DFL)
            raise(s)
        }
    }
}

private var signalSources: [DispatchSourceSignal] = []
private func installTermHandlers() {
    for sig in [SIGTERM, SIGINT, SIGHUP] {
        signal(sig, SIG_IGN)
        let src = DispatchSource.makeSignalSource(signal: sig, queue: .global())
        src.setEventHandler { Lifecycle.shutdown(0, why: "signal \(sig)") }
        src.resume()
        signalSources.append(src)
    }
}

// MARK: - Arguments

var socketPath: String?
var socketOnly = false
var argv = CommandLine.arguments.dropFirst().makeIterator()
while let a = argv.next() {
    switch a {
    case "--socket":
        guard let p = argv.next() else { dlog("--socket needs a path"); exit(2) }
        socketPath = (p as NSString).expandingTildeInPath
    case "--socket-only":
        socketOnly = true
    case "--guard-ms":
        guard let v = argv.next(), let d = Double(v) else { dlog("--guard-ms needs a number"); exit(2) }
        Safety.shared.setGuardMs(d)
    case "--ask-access":
        // Only ever run by the person, to set a Mac up: macOS shows its own prompts
        // (or lists the app in System Settings) and the person decides. Nothing here
        // grants anything, and normal running never asks.
        _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
        _ = CGRequestScreenCaptureAccess()
        _ = CGRequestListenEventAccess()
        _ = CGRequestPostEventAccess()
        let answered = DispatchSemaphore(value: 0)
        AVCaptureDevice.requestAccess(for: .audio) { _ in answered.signal() }
        _ = answered.wait(timeout: .now() + 90)
        let have = [("Accessibility", AXIsProcessTrusted()), ("Screen Recording", CGPreflightScreenCaptureAccess()),
                    ("Input Monitoring", CGPreflightListenEventAccess()), ("Microphone", Listener.micStatus() == "granted")]
        for (name, ok) in have { print("\(ok ? "ok     " : "MISSING")  \(name)") }
        exit(have.allSatisfy { $0.1 } ? 0 : 1)
    case "--selftest-pure":
        // Table-driven checks of the pure safety decisions (Policy.swift).
        // Shows nothing, posts nothing, reads nothing from the screen.
        exit(SelfTest.run())
    case "--version":
        FileHandle.standardError.write(Data("deskd \(deskdVersion)\n".utf8))
        exit(0)
    case "-h", "--help":
        FileHandle.standardError.write(Data("usage: deskd [--socket PATH [--socket-only]] [--guard-ms N] | --ask-access | --selftest-pure\n".utf8))
        exit(0)
    default:
        dlog("unknown argument \(a)")
        exit(2)
    }
}
if socketOnly && socketPath == nil {
    dlog("--socket-only needs --socket")
    exit(2)
}

signal(SIGPIPE, SIG_IGN)
setvbuf(stdout, nil, _IONBF, 0)
installCrashHandlers()
installTermHandlers()

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

AX.setup()
TapThread.shared.startAndWait()
if CGPreflightScreenCaptureAccess() { Capturer.shared.prewarm() }
_ = Cache.dir
Cache.startSweeper()
InputGate.shared.reviewOpen = { Overlay.reviewIsOpen }
SystemPromptMonitor.shared.startPolling()

NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { n in
    guard let a = n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication else { return }
    Hub.shared.emit("frontmost_changed", ["name": a.localizedName ?? NSNull(), "bundle_id": a.bundleIdentifier ?? NSNull(),
                                          "pid": Int(a.processIdentifier)])
}

DispatchQueue.main.async {
    Overlay.setup()
}

if let path = socketPath {
    let server = SocketServer(path: path)
    do {
        try server.start()
        Lifecycle.socketServer = server
    } catch let e as WireError {
        dlog("socket: \(e.message)")
        exit(1)
    } catch {
        dlog("socket: \(error)")
        exit(1)
    }
    // When the last socket client leaves, let go of everything visible.
    Hub.shared.onSocketClientsEmpty = {
        InputGate.shared.releaseAll()
        Overlay.hideAll()
    }
}

if !socketOnly {
    let stdoutSink = Hub.shared.addSink(fd: 1, isSocket: false)
    let reader = Thread {
        LineReader.run(fd: 0) { line in Router.shared.handleLine(line, sink: stdoutSink) }
        // EOF: the owner is gone.
        Lifecycle.shutdown(0, why: "stdin closed")
    }
    reader.name = "deskd.stdin"
    reader.start()
}

dlog("ready (pid \(getpid()), input monitor \(Safety.shared.tapAlive ? "on" : "OFF"))")
app.run()
