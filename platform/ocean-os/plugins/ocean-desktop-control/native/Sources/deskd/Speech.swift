import Foundation
import AVFoundation
import Speech

// MARK: - Speaking (no permission needed)

final class Speaker: NSObject, AVSpeechSynthesizerDelegate {
    static let shared = Speaker()
    private var synth: AVSpeechSynthesizer?
    private var ids: [ObjectIdentifier: String] = [:]   // main thread only
    private var counter = 0
    private let lock = NSLock()
    private var _speaking = false

    var speaking: Bool {
        lock.lock(); defer { lock.unlock() }
        return _speaking
    }

    private func synthesizer() -> AVSpeechSynthesizer {
        if let s = synth { return s }
        let s = AVSpeechSynthesizer()
        s.delegate = self
        synth = s
        return s
    }

    func speak(_ p: Params) throws -> JSON {
        let text = try p.reqString("text")
        guard !text.isEmpty, text.count <= 5000 else { throw badRequest("text must be 1..5000 characters") }
        let voiceName = try p.string("voice")
        let rate = try p.double("rate")
        if let r = rate, !(0...1).contains(r) { throw badRequest("rate must be within 0..1") }
        return onMain {
            counter += 1
            let id = "u\(counter)"
            let u = AVSpeechUtterance(string: text)
            if let v = voiceName {
                u.voice = AVSpeechSynthesisVoice(identifier: v)
                    ?? AVSpeechSynthesisVoice.speechVoices().first { $0.name.caseInsensitiveCompare(v) == .orderedSame }
                    ?? AVSpeechSynthesisVoice(language: v)
            }
            if let r = rate {
                u.rate = Float(Double(AVSpeechUtteranceMinimumSpeechRate) + r * Double(AVSpeechUtteranceMaximumSpeechRate - AVSpeechUtteranceMinimumSpeechRate))
            }
            ids[ObjectIdentifier(u)] = id
            synthesizer().speak(u)
            return ["utterance_id": id]
        }
    }

    func stop() -> JSON {
        stopNow()
        return ["ok": true]
    }

    /// Cut speech at once. Safe from any thread.
    func stopNow() {
        DispatchQueue.main.async {
            if let s = self.synth, s.isSpeaking || s.isPaused {
                s.stopSpeaking(at: .immediate)
            }
        }
    }

    func speechSynthesizer(_ s: AVSpeechSynthesizer, didStart u: AVSpeechUtterance) {
        lock.lock(); _speaking = true; lock.unlock()
        Hub.shared.emit("speak_started", ["utterance_id": ids[ObjectIdentifier(u)] ?? NSNull()])
    }

    private func finish(_ u: AVSpeechUtterance, interrupted: Bool) {
        let key = ObjectIdentifier(u)
        let id = ids[key]
        ids[key] = nil
        lock.lock(); _speaking = synth?.isSpeaking ?? false; lock.unlock()
        Hub.shared.emit("speak_done", ["utterance_id": id ?? NSNull(), "interrupted": interrupted])
    }

    func speechSynthesizer(_ s: AVSpeechSynthesizer, didFinish u: AVSpeechUtterance) {
        DispatchQueue.main.async { self.finish(u, interrupted: false) }
    }

    func speechSynthesizer(_ s: AVSpeechSynthesizer, didCancel u: AVSpeechUtterance) {
        DispatchQueue.main.async { self.finish(u, interrupted: true) }
    }
}

// MARK: - Voice activity detection over 16 kHz mono float

final class VAD {
    static let rate = 16_000.0
    static let frame = 320   // 20 ms

    var onStart: (() -> Void)?
    var onEnd: ((_ samples: [Float]) -> Void)?
    /// A short pause that may be the end: what was said so far, so the words can be ready when it is.
    var onPause: ((_ samples: [Float]) -> Void)?
    var onResume: (() -> Void)?

    private var carry: [Float] = []
    private var preroll: [Float] = []
    private var current: [Float] = []
    private var inSpeech = false
    private var loudRun = 0
    private var quietRun = 0
    private var floorDb: Double = -60
    private var framesSeen = 0

    private let startFrames = 4     // 80 ms above threshold
    private let endFrames = 25      // 500 ms below
    private let pauseFrames = 8     // 160 ms below
    private var paused = false
    private let prerollFrames = 15  // 300 ms kept before onset
    private let maxFrames = 1500    // 30 s cap

    func feed(_ samples: [Float]) {
        carry.append(contentsOf: samples)
        var i = 0
        while i + VAD.frame <= carry.count {
            process(Array(carry[i..<(i + VAD.frame)]))
            i += VAD.frame
        }
        carry.removeFirst(i)
    }

    func flush() {
        if inSpeech { endUtterance() }
        carry.removeAll()
        preroll.removeAll()
    }

    private func process(_ f: [Float]) {
        var sum: Float = 0
        for s in f { sum += s * s }
        let rms = sqrt(Double(sum) / Double(f.count))
        let db = 20 * log10(max(rms, 1e-7))
        framesSeen += 1
        if !inSpeech {
            // Track the noise floor while quiet: fast down, slow up.
            if db < floorDb { floorDb = 0.7 * floorDb + 0.3 * db } else if db < floorDb + 6 { floorDb = 0.98 * floorDb + 0.02 * db }
        }
        let startThr = max(floorDb + 12, -50)
        let endThr = max(floorDb + 7, -55)
        if !inSpeech {
            preroll.append(contentsOf: f)
            if preroll.count > prerollFrames * VAD.frame { preroll.removeFirst(preroll.count - prerollFrames * VAD.frame) }
            if db > startThr { loudRun += 1 } else { loudRun = 0 }
            if loudRun >= startFrames {
                inSpeech = true
                quietRun = 0
                current = preroll
                preroll.removeAll()
                onStart?()
            }
        } else {
            current.append(contentsOf: f)
            if db < endThr {
                quietRun += 1
                if quietRun == pauseFrames && !paused {
                    paused = true
                    onPause?(current)
                }
            } else {
                if paused && quietRun >= pauseFrames { onResume?() }
                if quietRun >= pauseFrames || !paused { paused = false }
                quietRun = 0
            }
            if quietRun >= endFrames || current.count >= maxFrames * VAD.frame { endUtterance() }
        }
    }

    private func endUtterance() {
        inSpeech = false
        loudRun = 0
        quietRun = 0
        paused = false
        let s = current
        current.removeAll()
        onEnd?(s)
    }
}

enum Wav {
    /// 16-bit PCM mono wav, owner-only, in the private cache.
    static func write16k(_ samples: [Float]) throws -> URL {
        var d = Data()
        func u32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
        let dataBytes = UInt32(samples.count * 2)
        d.append(contentsOf: Array("RIFF".utf8)); u32(36 + dataBytes)
        d.append(contentsOf: Array("WAVE".utf8))
        d.append(contentsOf: Array("fmt ".utf8)); u32(16); u16(1); u16(1); u32(16_000); u32(32_000); u16(2); u16(16)
        d.append(contentsOf: Array("data".utf8)); u32(dataBytes)
        d.reserveCapacity(d.count + samples.count * 2)
        for s in samples {
            let v = Int16(max(-1, min(1, s)) * 32767)
            u16(UInt16(bitPattern: v))
        }
        return try Capturer.writePrivate(d, ext: "wav")
    }
}

// MARK: - Hearing

final class Listener {
    static let shared = Listener()
    private let lock = NSLock()
    private var engine: AVAudioEngine?
    private var recognizer: SFSpeechRecognizer?
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var vad: VAD?
    private var utteranceStart: Double = 0
    private var _listening = false

    var listening: Bool {
        lock.lock(); defer { lock.unlock() }
        return _listening
    }

    static func micStatus() -> String {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: return "granted"
        case .denied, .restricted: return "denied"
        default: return "unknown"
        }
    }

    static func speechStatus() -> String {
        switch SFSpeechRecognizer.authorizationStatus() {
        case .authorized: return "granted"
        case .denied, .restricted: return "denied"
        default: return "unknown"
        }
    }

    private func makeVAD() -> VAD {
        let v = VAD()
        v.onStart = { [weak self] in
            self?.utteranceStart = monoMs()
            Hub.shared.emit("speech_start", [:])
        }
        v.onPause = { samples in
            guard samples.count >= Int(VAD.rate * 0.4), let url = try? Wav.write16k(samples) else { return }
            Hub.shared.emit("utterance_draft", ["path": url.path])
        }
        v.onResume = { Hub.shared.emit("speech_resumed", [:]) }
        v.onEnd = { samples in
            Hub.shared.emit("speech_end", [:])
            let ms = Int(Double(samples.count) / VAD.rate * 1000)
            guard ms >= 200 else { return }
            if let url = try? Wav.write16k(samples) {
                Hub.shared.emit("utterance", ["path": url.path, "ms": ms])
            }
        }
        return v
    }

    /// Convert any PCM buffer to 16 kHz mono float samples.
    static func to16kMono(_ buffer: AVAudioPCMBuffer, converter: AVAudioConverter) -> [Float] {
        let ratio = 16_000.0 / buffer.format.sampleRate
        let cap = AVAudioFrameCount(Double(buffer.frameLength) * ratio + 64)
        guard let out = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: cap) else { return [] }
        var fed = false
        var err: NSError?
        converter.convert(to: out, error: &err) { _, status in
            if fed { status.pointee = .noDataNow; return nil }
            fed = true
            status.pointee = .haveData
            return buffer
        }
        guard err == nil, let ch = out.floatChannelData else { return [] }
        return Array(UnsafeBufferPointer(start: ch[0], count: Int(out.frameLength)))
    }

    static let target16k: AVAudioFormat? = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 16_000, channels: 1, interleaved: false)

    func start(_ p: Params) throws -> JSON {
        let engineName = try p.oneOf("engine", ["apple", "pcm"], default: "pcm") ?? "pcm"
        let locale = try p.string("locale")
        // Never prompt: only proceed if access was already granted.
        guard AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else {
            throw WireError("not_permitted", "Microphone permission is not granted (System Settings > Privacy & Security > Microphone)")
        }
        if engineName == "apple" {
            guard SFSpeechRecognizer.authorizationStatus() == .authorized else {
                throw WireError("not_permitted", "Speech Recognition permission is not granted (System Settings > Privacy & Security > Speech Recognition)")
            }
        }
        lock.lock()
        if _listening { lock.unlock(); return ["listening": true] }
        lock.unlock()

        let eng = AVAudioEngine()
        let input = eng.inputNode
        let fmt = input.outputFormat(forBus: 0)
        guard fmt.sampleRate > 0, let target = Listener.target16k, let conv = AVAudioConverter(from: fmt, to: target) else {
            throw WireError("not_found", "no usable audio input device")
        }
        let v = makeVAD()
        var req: SFSpeechAudioBufferRecognitionRequest?
        if engineName == "apple" {
            let rec = locale.flatMap { SFSpeechRecognizer(locale: Locale(identifier: $0)) } ?? SFSpeechRecognizer()
            guard let r = rec, r.isAvailable, r.supportsOnDeviceRecognition else {
                throw WireError("not_found", "on-device speech recognition is not available for this locale")
            }
            let rq = SFSpeechAudioBufferRecognitionRequest()
            rq.requiresOnDeviceRecognition = true   // never the network
            rq.shouldReportPartialResults = true
            req = rq
            recognizer = r
            let started = monoMs()
            task = r.recognitionTask(with: rq) { result, error in
                if let res = result {
                    let text = res.bestTranscription.formattedString
                    if res.isFinal {
                        let segs = res.bestTranscription.segments
                        let conf = segs.isEmpty ? 0 : segs.map { Double($0.confidence) }.reduce(0, +) / Double(segs.count)
                        Hub.shared.emit("final", ["text": text, "ms": Int(monoMs() - started), "confidence": round3(conf)])
                    } else {
                        Hub.shared.emit("partial", ["text": text])
                    }
                }
                if let e = error { dlog("recognition ended: \(e.localizedDescription)") }
            }
        }
        input.installTap(onBus: 0, bufferSize: 1024, format: fmt) { buffer, _ in
            req?.append(buffer)
            let s = Listener.to16kMono(buffer, converter: conv)
            if !s.isEmpty { v.feed(s) }
        }
        eng.prepare()
        do { try eng.start() } catch {
            input.removeTap(onBus: 0)
            throw WireError("not_found", "audio engine failed to start: \(error.localizedDescription)")
        }
        lock.lock()
        engine = eng
        request = req
        vad = v
        _listening = true
        lock.unlock()
        return ["listening": true, "engine": engineName]
    }

    func stop() -> JSON {
        lock.lock()
        let eng = engine, rq = request, t = task, v = vad
        engine = nil; request = nil; task = nil; vad = nil
        _listening = false
        lock.unlock()
        eng?.inputNode.removeTap(onBus: 0)
        eng?.stop()
        rq?.endAudio()
        t?.finish()
        v?.flush()
        return ["listening": false]
    }

    /// Run a wav file through the same VAD/utterance path as the microphone.
    func inject(_ p: Params) throws -> JSON {
        let path = (try p.reqString("path") as NSString).expandingTildeInPath
        let url = URL(fileURLWithPath: path)
        let file: AVAudioFile
        do { file = try AVAudioFile(forReading: url) } catch {
            throw WireError("not_found", "cannot read audio file: \(error.localizedDescription)")
        }
        let fmt = file.processingFormat
        guard fmt.sampleRate > 0, let target = Listener.target16k, let conv = AVAudioConverter(from: fmt, to: target) else {
            throw badRequest("unsupported audio format")
        }
        let maxFrames = AVAudioFramePosition(fmt.sampleRate * 120)
        guard file.length <= maxFrames else { throw badRequest("file longer than 120 s") }
        var utterances = 0
        var starts = 0
        let v = makeVAD()
        let origEnd = v.onEnd
        v.onEnd = { s in
            if Int(Double(s.count) / VAD.rate * 1000) >= 200 { utterances += 1 }
            origEnd?(s)
        }
        let origStart = v.onStart
        v.onStart = { starts += 1; origStart?() }
        let t0 = monoMs()
        let chunk: AVAudioFrameCount = 16_000
        while file.framePosition < file.length {
            guard let buf = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: chunk) else { break }
            do { try file.read(into: buf, frameCount: chunk) } catch { break }
            if buf.frameLength == 0 { break }
            let s = Listener.to16kMono(buf, converter: conv)
            v.feed(s)
            if monoMs() - t0 > 9000 { break }
        }
        // Trailing silence so an utterance at the very end closes naturally.
        v.feed([Float](repeating: 0, count: 16_000))
        v.flush()
        let durMs = Int(Double(file.length) / fmt.sampleRate * 1000)
        return ["ok": true, "speech_starts": starts, "utterances": utterances, "audio_ms": durMs, "ms": Int(monoMs() - t0)]
    }
}
