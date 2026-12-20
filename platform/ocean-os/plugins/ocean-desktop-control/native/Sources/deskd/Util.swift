import Foundation
import Darwin

typealias JSON = [String: Any]

let deskdVersion = "0.1.0"

/// Diagnostics go to stderr only; stdout carries wire lines exclusively.
func dlog(_ message: String) {
    let line = "deskd: " + message + "\n"
    let data = Array(line.utf8)
    data.withUnsafeBufferPointer { buf in
        guard let base = buf.baseAddress else { return }
        var off = 0
        while off < buf.count {
            let n = Darwin.write(2, base + off, buf.count - off)
            if n <= 0 { return }
            off += n
        }
    }
}

/// Wall clock, unix seconds.
func wallNow() -> Double { Date().timeIntervalSince1970 }

/// Monotonic milliseconds.
func monoMs() -> Double {
    Double(DispatchTime.now().uptimeNanoseconds) / 1_000_000.0
}

func round3(_ v: Double) -> Double { (v * 1000).rounded() / 1000 }
func round1(_ v: Double) -> Double { (v * 10).rounded() / 10 }

/// A wire error with a snake_case code, and optional structured `data`
/// sent alongside `code` and `message`.
struct WireError: Error {
    let code: String
    let message: String
    let data: JSON?
    init(_ code: String, _ message: String, data: JSON? = nil) {
        self.code = code
        self.message = message
        self.data = data
    }
}

func badRequest(_ m: String) -> WireError { WireError("bad_request", m) }

/// Typed, validating accessors over request params. Never force-unwraps.
struct Params {
    let raw: JSON

    init(_ raw: Any?) {
        self.raw = (raw as? JSON) ?? [:]
    }

    func has(_ k: String) -> Bool {
        guard let v = raw[k] else { return false }
        return !(v is NSNull)
    }

    private func number(_ k: String) throws -> NSNumber? {
        guard let v = raw[k], !(v is NSNull) else { return nil }
        guard let n = v as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else {
            throw badRequest("'\(k)' must be a number")
        }
        let d = n.doubleValue
        guard d.isFinite else { throw badRequest("'\(k)' must be finite") }
        return n
    }

    func double(_ k: String) throws -> Double? {
        try number(k)?.doubleValue
    }

    func int(_ k: String) throws -> Int? {
        guard let n = try number(k) else { return nil }
        let d = n.doubleValue
        guard d.rounded() == d, abs(d) < 1e15 else { throw badRequest("'\(k)' must be an integer") }
        return Int(d)
    }

    func bool(_ k: String) throws -> Bool? {
        guard let v = raw[k], !(v is NSNull) else { return nil }
        guard let n = v as? NSNumber, CFGetTypeID(n) == CFBooleanGetTypeID() else {
            throw badRequest("'\(k)' must be a boolean")
        }
        return n.boolValue
    }

    func string(_ k: String) throws -> String? {
        guard let v = raw[k], !(v is NSNull) else { return nil }
        guard let s = v as? String else { throw badRequest("'\(k)' must be a string") }
        return s
    }

    func reqDouble(_ k: String) throws -> Double {
        guard let v = try double(k) else { throw badRequest("missing '\(k)'") }
        return v
    }

    func reqString(_ k: String) throws -> String {
        guard let v = try string(k) else { throw badRequest("missing '\(k)'") }
        return v
    }

    func oneOf(_ k: String, _ allowed: [String], default def: String? = nil) throws -> String? {
        guard let s = try string(k) else { return def }
        guard allowed.contains(s) else {
            throw badRequest("'\(k)' must be one of \(allowed.joined(separator: ", "))")
        }
        return s
    }

    /// A numeric array of exactly `count` finite numbers.
    func numbers(_ k: String, count: Int) throws -> [Double]? {
        guard let v = raw[k], !(v is NSNull) else { return nil }
        guard let arr = v as? [Any], arr.count == count else {
            throw badRequest("'\(k)' must be an array of \(count) numbers")
        }
        var out: [Double] = []
        for item in arr {
            guard let n = item as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID(), n.doubleValue.isFinite else {
                throw badRequest("'\(k)' must be an array of \(count) numbers")
            }
            out.append(n.doubleValue)
        }
        return out
    }

    func array(_ k: String) throws -> [Any]? {
        guard let v = raw[k], !(v is NSNull) else { return nil }
        guard let arr = v as? [Any] else { throw badRequest("'\(k)' must be an array") }
        return arr
    }

    func stringArray(_ k: String) throws -> [String]? {
        guard let arr = try array(k) else { return nil }
        var out: [String] = []
        for item in arr {
            guard let s = item as? String else { throw badRequest("'\(k)' must be an array of strings") }
            out.append(s)
        }
        return out
    }
}

/// Run an async throwing operation synchronously from a background thread,
/// with a hard timeout. Must never be called on the main thread.
final class BlockingBox<T>: @unchecked Sendable {
    var result: Result<T, Error>?
}

func runBlocking<T>(timeout: Double, _ op: @escaping () async throws -> T) throws -> T {
    let box = BlockingBox<T>()
    let sem = DispatchSemaphore(value: 0)
    let task = Task.detached {
        do { box.result = .success(try await op()) } catch { box.result = .failure(error) }
        sem.signal()
    }
    if sem.wait(timeout: .now() + timeout) == .timedOut {
        task.cancel()
        throw WireError("timeout", "operation exceeded \(Int(timeout * 1000)) ms")
    }
    guard let r = box.result else { throw WireError("internal", "no result") }
    return try r.get()
}

/// Run a block on the main thread synchronously (safe if already on main).
func onMain<T>(_ body: () throws -> T) rethrows -> T {
    if Thread.isMainThread { return try body() }
    return try DispatchQueue.main.sync(execute: body)
}
