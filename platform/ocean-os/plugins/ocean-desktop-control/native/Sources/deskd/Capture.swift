import Foundation
import AppKit
import ScreenCaptureKit
import ImageIO
import UniformTypeIdentifiers
import CoreGraphics

/// Private, owner-only cache directory for captures and utterances.
enum Cache {
    static let dir: URL = {
        let base = FileManager.default.temporaryDirectory  // per-user /var/folders/.../T
        let d = base.appendingPathComponent("deskd-\(getpid())", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        chmod(d.path, 0o700)
        return d
    }()
    static let ttl: Double = 120
    private static var timer: DispatchSourceTimer?

    static func newFile(_ ext: String) -> URL {
        dir.appendingPathComponent("\(Int(wallNow() * 1000))-\(UUID().uuidString.prefix(8)).\(ext)")
    }

    static func startSweeper() {
        let t = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
        t.schedule(deadline: .now() + 15, repeating: 15)
        t.setEventHandler { sweep(olderThan: ttl) }
        t.resume()
        timer = t
    }

    static func sweep(olderThan age: Double) {
        let fm = FileManager.default
        guard let items = try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.contentModificationDateKey]) else { return }
        let cutoff = Date(timeIntervalSinceNow: -age)
        for u in items {
            let m = (try? u.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantPast
            if m < cutoff { try? fm.removeItem(at: u) }
        }
    }

    static func removeAll() {
        try? FileManager.default.removeItem(at: dir)
    }
}

struct DisplayInfo {
    let id: CGDirectDisplayID
    let bounds: CGRect   // global points, top-left origin
    let scale: Double
    let main: Bool
}

enum Displays {
    static func all() -> [DisplayInfo] {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        return ids.prefix(Int(count)).map { id in
            let b = CGDisplayBounds(id)
            var scale = 1.0
            if let mode = CGDisplayCopyDisplayMode(id), mode.width > 0 {
                scale = Double(mode.pixelWidth) / Double(mode.width)
            }
            return DisplayInfo(id: id, bounds: b, scale: scale, main: CGDisplayIsMain(id) != 0)
        }
    }

    static func wire() -> [JSON] {
        all().map { d in
            ["id": Int(d.id), "x": d.bounds.origin.x, "y": d.bounds.origin.y, "w": d.bounds.width,
             "h": d.bounds.height, "scale": d.scale, "main": d.main]
        }
    }
}

/// 32x18 luma grid used for the `change` metric and settle detection.
struct LumaGrid {
    static let w = 32, h = 18
    var cells: [UInt8]

    init?(_ image: CGImage) {
        var buf = [UInt8](repeating: 0, count: LumaGrid.w * LumaGrid.h)
        let ok: Bool = buf.withUnsafeMutableBytes { raw -> Bool in
            guard let ctx = CGContext(data: raw.baseAddress, width: LumaGrid.w, height: LumaGrid.h, bitsPerComponent: 8,
                                      bytesPerRow: LumaGrid.w, space: CGColorSpaceCreateDeviceGray(),
                                      bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
            ctx.interpolationQuality = .medium
            ctx.draw(image, in: CGRect(x: 0, y: 0, width: LumaGrid.w, height: LumaGrid.h))
            return true
        }
        guard ok else { return nil }
        cells = buf
    }

    /// Fraction of cells whose luma differs by more than `tol`.
    func diff(_ o: LumaGrid, tol: Int = 4) -> Double {
        var n = 0
        for i in 0..<cells.count where abs(Int(cells[i]) - Int(o.cells[i])) > tol { n += 1 }
        return Double(n) / Double(cells.count)
    }
}

final class Capturer {
    static let shared = Capturer()

    private let lock = NSLock()
    private var content: SCShareableContent?
    private var contentAt: Double = 0
    private var contentHasSelf = false
    private var lastGrid: [String: LumaGrid] = [:]
    private(set) var usedFallback = false
    /// Bumped by the overlay when its windows appear, so exclusion is refreshed.
    var overlayGeneration = 0
    private var contentGeneration = -1

    struct Shot {
        let image: CGImage
        let display: DisplayInfo
        let regionPt: CGRect   // global points
        let fallback: Bool
    }

    /// Fetch the shareable-content list once at startup so the first
    /// capture is warm (the cold call costs 100-250 ms).
    func prewarm() {
        DispatchQueue.global(qos: .utility).async {
            let t0 = monoMs()
            do {
                _ = try self.shareable()
                // One tiny screenshot too: the first SCScreenshotManager call
                // pays a further ~60 ms of setup.
                _ = try? self.capture(Params(["region": [0, 0, 8, 8], "out": "b64", "format": "png"] as JSON))
                dlog("screen capture warm in \(Int(monoMs() - t0)) ms")
            } catch {
                dlog("screen capture prewarm failed: \(error)")
            }
        }
    }

    private func shareable() throws -> SCShareableContent {
        lock.lock()
        let cached = content
        let age = monoMs() - contentAt
        let sameGen = contentGeneration == overlayGeneration
        let refreshing = contentRefreshing
        lock.unlock()
        if let c = cached, sameGen {
            // The filter excludes deskd by application, so a list that is a
            // little old is still correct; refresh it off the request path.
            if age > 10_000 && !refreshing {
                lock.lock(); contentRefreshing = true; lock.unlock()
                DispatchQueue.global(qos: .utility).async {
                    _ = try? self.fetchContent()
                    self.lock.lock(); self.contentRefreshing = false; self.lock.unlock()
                }
            }
            return c
        }
        return try fetchContent()
    }

    private func fetchContent() throws -> SCShareableContent {
        let c = try runBlocking(timeout: 3) {
            try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        }
        lock.lock()
        content = c
        contentAt = monoMs()
        contentGeneration = overlayGeneration
        contentHasSelf = c.applications.contains { $0.processID == getpid() }
        lock.unlock()
        return c
    }

    private var contentRefreshing = false

    func invalidate() {
        lock.lock()
        content = nil
        lock.unlock()
    }

    func pickDisplay(_ id: Int?, region: CGRect?) throws -> DisplayInfo {
        let all = Displays.all()
        if let id = id {
            guard let d = all.first(where: { Int($0.id) == id }) else { throw WireError("not_found", "no display \(id)") }
            return d
        }
        if let r = region {
            let c = CGPoint(x: r.midX, y: r.midY)
            if let d = all.first(where: { $0.bounds.contains(c) }) { return d }
            if let d = all.first(where: { $0.bounds.intersects(r) }) { return d }
            throw badRequest("region is not on any display")
        }
        guard let d = all.first(where: { $0.main }) ?? all.first else { throw WireError("not_found", "no display") }
        return d
    }

    /// Capture `region` (global points, nil = whole display) at most `maxWidth` pixels wide.
    func shoot(display d: DisplayInfo, region: CGRect?, maxWidth: Int?, cursor: Bool) throws -> Shot {
        let reg = (region ?? d.bounds).intersection(d.bounds)
        guard !reg.isNull, reg.width >= 1, reg.height >= 1 else { throw badRequest("region is empty after clipping to the display") }
        let nativeW = reg.width * d.scale
        var outW = nativeW
        if let mw = maxWidth, Double(mw) < nativeW { outW = Double(mw) }
        let outH = max(1, (outW * reg.height / reg.width).rounded())
        outW = max(1, outW.rounded())
        do {
            let c = try shareable()
            guard let scd = c.displays.first(where: { $0.displayID == d.id }) else {
                invalidate()
                throw WireError("not_found", "display not in shareable content")
            }
            let me = c.applications.filter { $0.processID == getpid() }
            let filter = SCContentFilter(display: scd, excludingApplications: me, exceptingWindows: [])
            let cfg = SCStreamConfiguration()
            cfg.sourceRect = CGRect(x: reg.origin.x - d.bounds.origin.x, y: reg.origin.y - d.bounds.origin.y,
                                    width: reg.width, height: reg.height)
            cfg.width = Int(outW)
            cfg.height = Int(outH)
            cfg.showsCursor = cursor
            cfg.pixelFormat = kCVPixelFormatType_32BGRA
            cfg.scalesToFit = true
            if #available(macOS 14.2, *) { cfg.includeChildWindows = true }
            let img = try runBlocking(timeout: 3) {
                try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
            }
            return Shot(image: img, display: d, regionPt: reg, fallback: false)
        } catch let e as WireError where e.code == "timeout" {
            // ScreenCaptureKit accepted the call and never answered. The
            // window-server fallback goes through the same service on this
            // macOS and hangs the same way, so do not wait twice.
            dlog("ScreenCaptureKit did not answer within 3 s; not trying the fallback")
            throw WireError("not_permitted", "screen capture did not answer (ScreenCaptureKit timed out). Seen when another, different build of this same binary path is running at the same time: run one deskd per binary path, or check for a pending screen-recording alert")
        } catch {
            // Fallback: window-server capture of everything below deskd's
            // lowest overlay window, so the overlay is still left out. It is
            // bounded too: when ScreenCaptureKit hangs (seen when a system
            // privacy alert for this binary is pending) this can hang as well.
            dlog("ScreenCaptureKit capture failed (\(error)); using CGWindowList fallback")
            let below = Overlay.lowestWindowNumber()
            let img0 = try? runBlocking(timeout: 3) { () async -> CGImage? in
                below.map { CGWindowListCreateImage(reg, .optionOnScreenBelowWindow, CGWindowID($0), [.bestResolution]) }
                    ?? CGWindowListCreateImage(reg, .optionOnScreenOnly, kCGNullWindowID, [.bestResolution])
            }
            guard let img = img0 ?? nil else {
                throw WireError("not_permitted", "screen capture did not answer (ScreenCaptureKit and the window-server fallback both failed or timed out; check Screen Recording for this binary and any pending privacy alert)")
            }
            let scaled = Capturer.scale(img, toWidth: Int(outW), height: Int(outH)) ?? img
            lock.lock(); usedFallback = true; lock.unlock()
            return Shot(image: scaled, display: d, regionPt: reg, fallback: true)
        }
    }

    static func scale(_ img: CGImage, toWidth w: Int, height h: Int) -> CGImage? {
        if img.width == w && img.height == h { return img }
        guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue) else { return nil }
        ctx.interpolationQuality = .high
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
        return ctx.makeImage()
    }

    func change(key: String, grid: LumaGrid?) -> Double {
        guard let g = grid else { return 1 }
        lock.lock(); defer { lock.unlock() }
        let prev = lastGrid[key]
        lastGrid[key] = g
        guard let p = prev else { return 1 }
        return g.diff(p)
    }

    static func encode(_ img: CGImage, format: String, quality: Double) -> Data? {
        let data = NSMutableData()
        let type = (format == "png" ? UTType.png : UTType.jpeg).identifier as CFString
        guard let dest = CGImageDestinationCreateWithData(data, type, 1, nil) else { return nil }
        var props: [CFString: Any] = [:]
        if format != "png" { props[kCGImageDestinationLossyCompressionQuality] = quality }
        CGImageDestinationAddImage(dest, img, props as CFDictionary)
        guard CGImageDestinationFinalize(dest) else { return nil }
        return data as Data
    }

    static func writePrivate(_ data: Data, ext: String) throws -> URL {
        let url = Cache.newFile(ext)
        guard FileManager.default.createFile(atPath: url.path, contents: data, attributes: [.posixPermissions: 0o600]) else {
            throw WireError("internal", "could not write capture file")
        }
        return url
    }

    /// The same picture with everything outside `keep` (global points) painted flat grey,
    /// so a place in it is still the same place on the screen.
    static func masked(_ img: CGImage, keep: CGRect, region: CGRect) -> CGImage? {
        let w = img.width, h = img.height
        guard region.width > 0, region.height > 0,
              let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
        let full = CGRect(x: 0, y: 0, width: w, height: h)
        ctx.setFillColor(red: 0.5, green: 0.5, blue: 0.5, alpha: 1)
        ctx.fill(full)
        let k = keep.intersection(region)
        if !k.isNull, k.width > 0, k.height > 0 {
            let sx = CGFloat(w) / region.width, sy = CGFloat(h) / region.height
            // Core Graphics counts up from the bottom; screen points count down from the top.
            ctx.clip(to: CGRect(x: (k.minX - region.minX) * sx, y: CGFloat(h) - (k.maxY - region.minY) * sy,
                                width: k.width * sx, height: k.height * sy))
            ctx.draw(img, in: full)
        }
        return ctx.makeImage()
    }

    // MARK: methods

    func capture(_ p: Params) throws -> JSON {
        let t0 = monoMs()
        var region: CGRect? = nil
        if let r = try p.numbers("region", count: 4) {
            guard r[2] > 0, r[3] > 0 else { throw badRequest("region width and height must be positive") }
            region = CGRect(x: r[0], y: r[1], width: r[2], height: r[3])
        }
        let maxWidth = try p.int("max_width")
        if let mw = maxWidth, mw < 16 || mw > 16384 { throw badRequest("max_width must be within 16..16384") }
        let format = try p.oneOf("format", ["jpeg", "png"], default: "jpeg") ?? "jpeg"
        let quality = try p.double("quality") ?? 0.7
        guard (0...1).contains(quality) else { throw badRequest("quality must be within 0..1") }
        let out = try p.oneOf("out", ["path", "b64"], default: "path") ?? "path"
        let cursor = try p.bool("cursor") ?? false
        var keep: CGRect? = nil
        if let r = try p.numbers("keep", count: 4) {
            guard r[2] > 0, r[3] > 0 else { throw badRequest("keep width and height must be positive") }
            keep = CGRect(x: r[0], y: r[1], width: r[2], height: r[3])
        }
        let d = try pickDisplay(try p.int("display"), region: region)
        let shot = try shoot(display: d, region: region, maxWidth: maxWidth, cursor: cursor)
        let tShot = monoMs()
        let key = "\(d.id)|" + (region.map { "\($0.origin.x),\($0.origin.y),\($0.width),\($0.height)" } ?? "full")
        let ch = change(key: key, grid: LumaGrid(shot.image))
        var image = shot.image
        if let k = keep {
            // Never fall back to the whole picture: the caller asked for the rest to be left out.
            guard let m = Capturer.masked(shot.image, keep: k, region: shot.regionPt) else {
                throw WireError("internal", "could not paint out the rest of the picture")
            }
            image = m
        }
        guard let data = Capturer.encode(image, format: format, quality: quality) else {
            throw WireError("internal", "image encoding failed")
        }
        let w = shot.image.width, h = shot.image.height
        var res: JSON = [
            "w": w, "h": h,
            "origin": [shot.regionPt.origin.x, shot.regionPt.origin.y],
            "scale_x": Double(shot.regionPt.width) / Double(w),
            "scale_y": Double(shot.regionPt.height) / Double(h),
            "ts": wallNow(),
            "change": round3(ch),
            "display": Int(d.id),
            "bytes": data.count,
        ]
        if out == "b64" {
            res["b64"] = data.base64EncodedString()
        } else {
            res["path"] = try Capturer.writePrivate(data, ext: format == "png" ? "png" : "jpg").path
        }
        if shot.fallback { res["fallback"] = "cgwindowlist" }
        if keep != nil { res["kept"] = true }
        res["ms"] = ["capture": round1(tShot - t0), "total": round1(monoMs() - t0)]
        return res
    }

    /// Small capture used only for settle detection.
    func grid(display d: DisplayInfo) throws -> LumaGrid {
        let shot = try shoot(display: d, region: nil, maxWidth: 192, cursor: false)
        guard let g = LumaGrid(shot.image) else { throw WireError("internal", "grid failed") }
        return g
    }

    func waitSettled(_ p: Params) throws -> JSON {
        let timeout = min(10_000, max(50, try p.double("timeout_ms") ?? 3000))
        let settle = min(5000, max(30, try p.double("settle_ms") ?? 250))
        let d = try pickDisplay(try p.int("display"), region: nil)
        let t0 = monoMs()
        var prev = try grid(display: d)
        var stableSince = monoMs()
        var frames = 1
        // Tolerate two cells (a blinking caret) between consecutive frames.
        let tol = 2.0 / Double(LumaGrid.w * LumaGrid.h) + 1e-9
        while true {
            let now = monoMs()
            if now - stableSince >= settle {
                return ["settled": true, "waited_ms": Int(now - t0), "frames": frames]
            }
            if now - t0 >= timeout {
                return ["settled": false, "waited_ms": Int(now - t0), "frames": frames]
            }
            Thread.sleep(forTimeInterval: 0.03)
            let g = try grid(display: d)
            frames += 1
            if g.diff(prev) > tol { stableSince = monoMs() }
            prev = g
        }
    }
}

/// Background screen watcher emitting `frame` and `settled` events.
final class Watcher {
    static let shared = Watcher()
    private let queue = DispatchQueue(label: "deskd.watch")
    private var timer: DispatchSourceTimer?
    private var seq = 0
    private var prev: LumaGrid?
    private var lastChangeMono: Double = 0
    private var settledSent = true
    private var cfg = (fps: 2.0, maxWidth: 1280, threshold: 0.02, settleMs: 250.0, display: CGDirectDisplayID(0))

    func start(_ p: Params) throws -> JSON {
        let fps = try p.double("fps") ?? 2
        guard fps >= 1, fps <= 10 else { throw badRequest("fps must be within 1..10") }
        let mw = try p.int("max_width") ?? 1280
        guard mw >= 16, mw <= 16384 else { throw badRequest("max_width must be within 16..16384") }
        let th = try p.double("change_threshold") ?? 0.02
        guard (0...1).contains(th) else { throw badRequest("change_threshold must be within 0..1") }
        let settle = try p.double("settle_ms") ?? 250
        guard settle >= 0, settle <= 10_000 else { throw badRequest("settle_ms must be within 0..10000") }
        let d = try Capturer.shared.pickDisplay(try p.int("display"), region: nil)
        queue.sync {
            timer?.cancel()
            cfg = (fps, mw, th, settle, d.id)
            prev = nil
            settledSent = true
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now(), repeating: 1.0 / fps, leeway: .milliseconds(5))
            t.setEventHandler { [weak self] in self?.tick() }
            t.resume()
            timer = t
        }
        return ["watching": true, "fps": fps, "display": Int(d.id)]
    }

    func stop() -> JSON {
        queue.sync {
            timer?.cancel()
            timer = nil
        }
        return ["watching": false]
    }

    var active: Bool { queue.sync { timer != nil } }

    private func tick() {
        guard let d = Displays.all().first(where: { $0.id == cfg.display }) else { return }
        guard let shot = try? Capturer.shared.shoot(display: d, region: nil, maxWidth: cfg.maxWidth, cursor: false),
              let g = LumaGrid(shot.image) else { return }
        let now = monoMs()
        let ch = prev.map { g.diff($0) } ?? 1
        prev = g
        let anyChange = ch > 2.0 / Double(LumaGrid.w * LumaGrid.h)
        if anyChange {
            lastChangeMono = now
            settledSent = false
        }
        if ch > cfg.threshold {
            seq += 1
            guard let data = Capturer.encode(shot.image, format: "jpeg", quality: 0.7),
                  let url = try? Capturer.writePrivate(data, ext: "jpg") else { return }
            Hub.shared.emit("frame", [
                "seq": seq, "change": round3(ch), "path": url.path, "w": shot.image.width, "h": shot.image.height,
                "origin": [shot.regionPt.origin.x, shot.regionPt.origin.y],
                "scale_x": Double(shot.regionPt.width) / Double(shot.image.width),
                "scale_y": Double(shot.regionPt.height) / Double(shot.image.height),
                "display": Int(d.id),
            ])
        }
        if !settledSent && now - lastChangeMono >= cfg.settleMs {
            settledSent = true
            Hub.shared.emit("settled", ["seq": seq, "quiet_ms": Int(now - lastChangeMono)])
        }
    }
}
