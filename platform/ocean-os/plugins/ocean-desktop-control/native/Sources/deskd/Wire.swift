import Foundation
import Darwin

/// One output stream (stdout or a socket client). Writes whole lines under a lock.
final class Sink {
    let id: Int
    let fd: Int32
    let isSocket: Bool
    private let lock = NSLock()
    private(set) var dead = false

    init(id: Int, fd: Int32, isSocket: Bool) {
        self.id = id
        self.fd = fd
        self.isSocket = isSocket
    }

    /// Returns false if the peer is gone.
    @discardableResult
    func writeLine(_ data: Data) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if dead { return false }
        var buf = data
        buf.append(0x0A)
        let ok: Bool = buf.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var off = 0
            while off < raw.count {
                let n = Darwin.write(fd, base + off, raw.count - off)
                if n < 0 {
                    if errno == EINTR { continue }
                    return false
                }
                if n == 0 { return false }
                off += n
            }
            return true
        }
        if !ok { dead = true }
        return ok
    }

    func markDead() {
        lock.lock()
        dead = true
        lock.unlock()
    }
}

/// Fan-out of responses and events to every connected sink.
final class Hub {
    static let shared = Hub()
    private let lock = NSLock()
    private var sinks: [Int: Sink] = [:]
    private var nextId = 1
    var onSocketClientsEmpty: (() -> Void)?

    func addSink(fd: Int32, isSocket: Bool) -> Sink {
        lock.lock()
        defer { lock.unlock() }
        let s = Sink(id: nextId, fd: fd, isSocket: isSocket)
        nextId += 1
        sinks[s.id] = s
        return s
    }

    func removeSink(_ s: Sink) {
        lock.lock()
        sinks[s.id] = nil
        let socketsLeft = sinks.values.contains { $0.isSocket }
        lock.unlock()
        s.markDead()
        if s.isSocket && !socketsLeft { onSocketClientsEmpty?() }
    }

    static func encode(_ obj: JSON) -> Data? {
        guard JSONSerialization.isValidJSONObject(obj) else { return nil }
        return try? JSONSerialization.data(withJSONObject: obj, options: [.withoutEscapingSlashes])
    }

    func respond(_ sink: Sink, id: Any, result: Any) {
        let obj: JSON = ["id": id, "result": result]
        if let d = Hub.encode(obj) {
            sink.writeLine(d)
        } else {
            respondError(sink, id: id, WireError("internal", "result was not serialisable"))
        }
    }

    func respondError(_ sink: Sink, id: Any, _ err: WireError) {
        var e: JSON = ["code": err.code, "message": err.message]
        if let d = err.data { e["data"] = d }
        let obj: JSON = ["id": id, "error": e]
        if let d = Hub.encode(obj) { sink.writeLine(d) }
    }

    /// Unsolicited event to every client.
    func emit(_ name: String, _ fields: JSON = [:]) {
        var f = fields
        f["ts"] = wallNow()
        emitRaw(name, f)
    }

    /// Event whose fields already carry `ts`.
    func emitRaw(_ name: String, _ fields: JSON) {
        var obj = fields
        obj["event"] = name
        guard let d = Hub.encode(obj) else {
            dlog("event \(name) not serialisable")
            return
        }
        lock.lock()
        let all = Array(sinks.values)
        lock.unlock()
        for s in all { s.writeLine(d) }
    }
}

/// Reads newline-delimited JSON from a file descriptor and dispatches requests.
final class LineReader {
    static let maxLine = 4 * 1024 * 1024

    /// Blocks until EOF. Calls `onLine` for each complete line.
    static func run(fd: Int32, onLine: (Data) -> Void) {
        var pending = Data()
        var buf = [UInt8](repeating: 0, count: 65536)
        var discarding = false
        while true {
            let n = buf.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return -1 }
                return Darwin.read(fd, base, raw.count)
            }
            if n < 0 {
                if errno == EINTR { continue }
                return
            }
            if n == 0 { return }
            pending.append(contentsOf: buf[0..<n])
            while let nl = pending.firstIndex(of: 0x0A) {
                let line = pending.subdata(in: pending.startIndex..<nl)
                pending.removeSubrange(pending.startIndex...nl)
                if discarding {
                    discarding = false
                    continue
                }
                if !line.isEmpty { onLine(line) }
            }
            if pending.count > maxLine {
                dlog("dropping over-long line")
                pending.removeAll()
                discarding = true
            }
        }
    }
}

/// Unix domain socket server: mode 0600 socket, 0700 parent directory.
final class SocketServer {
    let path: String
    private var listenFd: Int32 = -1

    init(path: String) { self.path = path }

    func start() throws {
        let url = URL(fileURLWithPath: path)
        let dir = url.deletingLastPathComponent().path
        let fm = FileManager.default
        var isDir: ObjCBool = false
        if fm.fileExists(atPath: dir, isDirectory: &isDir) {
            guard isDir.boolValue else { throw WireError("bad_request", "socket parent is not a directory") }
            var st = stat()
            guard stat(dir, &st) == 0 else { throw WireError("internal", "cannot stat socket directory") }
            if st.st_uid != getuid() || (st.st_mode & 0o077) != 0 {
                throw WireError("not_permitted", "socket directory \(dir) must be owned by this user with mode 0700")
            }
        } else {
            try fm.createDirectory(atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            chmod(dir, 0o700)
        }
        // Replace a stale socket, never a regular file.
        var st = stat()
        if lstat(path, &st) == 0 {
            if (st.st_mode & S_IFMT) == S_IFSOCK {
                unlink(path)
            } else {
                throw WireError("bad_request", "\(path) exists and is not a socket")
            }
        }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw WireError("internal", "socket() failed") }
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let cap = MemoryLayout.size(ofValue: addr.sun_path)
        guard bytes.count < cap else {
            close(fd)
            throw WireError("bad_request", "socket path too long")
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            for (i, b) in bytes.enumerated() { raw[i] = b }
            raw[bytes.count] = 0
        }
        let oldMask = umask(0o177)
        let rc = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        umask(oldMask)
        guard rc == 0 else {
            close(fd)
            throw WireError("internal", "bind failed: \(String(cString: strerror(errno)))")
        }
        chmod(path, 0o600)
        guard listen(fd, 16) == 0 else {
            close(fd)
            throw WireError("internal", "listen failed")
        }
        listenFd = fd
        let t = Thread { [weak self] in self?.acceptLoop() }
        t.name = "deskd.accept"
        t.start()
    }

    private func acceptLoop() {
        while true {
            let cfd = accept(listenFd, nil, nil)
            if cfd < 0 {
                if errno == EINTR { continue }
                return
            }
            // Only the same user may connect.
            var uid: uid_t = 0
            var gid: gid_t = 0
            if getpeereid(cfd, &uid, &gid) != 0 || uid != getuid() {
                close(cfd)
                continue
            }
            var one: Int32 = 1
            setsockopt(cfd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
            var tv = timeval(tv_sec: 2, tv_usec: 0)
            setsockopt(cfd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            let sink = Hub.shared.addSink(fd: cfd, isSocket: true)
            let t = Thread {
                LineReader.run(fd: cfd) { line in Router.shared.handleLine(line, sink: sink) }
                Hub.shared.removeSink(sink)
                Router.shared.forget(sink)
                close(cfd)
            }
            t.name = "deskd.client.\(sink.id)"
            t.start()
        }
    }

    func cleanup() {
        if listenFd >= 0 { close(listenFd) }
        unlink(path)
    }
}
