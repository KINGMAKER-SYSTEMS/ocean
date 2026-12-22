import Foundation
import AppKit

// MARK: - Visual language

enum Look {
    static let surface = NSColor(calibratedWhite: 0.07, alpha: 0.84)
    static let surfaceBorder = NSColor(calibratedWhite: 1, alpha: 0.10)
    static let text = NSColor(calibratedWhite: 1, alpha: 0.94)
    static let textDim = NSColor(calibratedWhite: 1, alpha: 0.62)
    static let accent = NSColor(srgbRed: 0.35, green: 0.64, blue: 1.0, alpha: 1)
    static let warn = NSColor(srgbRed: 1.0, green: 0.73, blue: 0.28, alpha: 1)
    static let danger = NSColor(srgbRed: 0.98, green: 0.38, blue: 0.36, alpha: 1)
    static let neutral = NSColor(calibratedWhite: 1, alpha: 0.75)
    static let ok = NSColor(srgbRed: 0.40, green: 0.82, blue: 0.55, alpha: 1)

    static func font(_ size: CGFloat, _ weight: NSFont.Weight = .regular) -> NSFont {
        NSFont.systemFont(ofSize: size, weight: weight)
    }

    static func attrs(_ size: CGFloat, _ weight: NSFont.Weight = .regular, _ color: NSColor = text) -> [NSAttributedString.Key: Any] {
        let ps = NSMutableParagraphStyle()
        ps.lineBreakMode = .byWordWrapping
        return [.font: font(size, weight), .foregroundColor: color, .paragraphStyle: ps]
    }

    static func card(_ r: NSRect, radius: CGFloat = 10) {
        let path = NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius)
        surface.setFill()
        path.fill()
        surfaceBorder.setStroke()
        path.lineWidth = 1
        path.stroke()
    }

    static func stateColor(_ s: String) -> NSColor {
        switch s {
        case "listening": return ok
        case "thinking": return neutral
        case "acting": return accent
        case "paused", "review": return warn
        case "stopped", "error": return danger
        default: return textDim
        }
    }
}

/// Never key, never main: the overlay must not steal focus from the user.
final class OverlayPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }

    init(frame: NSRect, level: Int, clickThrough: Bool) {
        super.init(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        ignoresMouseEvents = clickThrough
        self.level = NSWindow.Level(rawValue: level)
        collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary, .ignoresCycle]
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        isFloatingPanel = true
        becomesKeyOnlyIfNeeded = true
        animationBehavior = .none
        // Stay visible to screen sharing / remote desktop so a remote person
        // sees the stop control and review card; deskd's own captures exclude
        // these windows with a ScreenCaptureKit filter instead.
        sharingType = .readOnly
        setAccessibilityElement(false)
    }
}

private func isOurEvent(_ e: NSEvent) -> Bool {
    e.cgEvent?.getIntegerValueField(.eventSourceUserData) == deskdEventTag
}

// MARK: - Model (main thread only)

struct CaptionItem { let text: String; let role: String; let expires: Double }
struct HighlightItem { let rect: CGRect; let label: String?; let style: String; let expires: Double }
struct PointerItem { let pt: CGPoint; let label: String?; let expires: Double }
struct PlanStep { let text: String; let state: String }

final class ReviewState {
    let title: String
    let detail: String
    let risk: String
    let onTimeout: String
    let timeoutMs: Double
    let highlight: CGRect?
    let opened = monoMs()
    let sem = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private(set) var decision: String?
    private(set) var via: String?
    private(set) var reason: String?
    // Input from the person seen while the card was open (N2), frozen when
    // the card is decided. Kinds only, never key codes or positions.
    private var activity: [String] = []
    private var activityOverflow = false
    private(set) var userActive = false
    static let maxActivity = 64
    private var shownAtMs: Double?
    private var keysCapturedValue = true

    /// Whether the swallowing key tap is installed for this card (set before it is drawn).
    var keysCaptured: Bool {
        get { lock.lock(); defer { lock.unlock() }; return keysCapturedValue }
        set { lock.lock(); keysCapturedValue = newValue; lock.unlock() }
    }

    /// The card has just been drawn.
    func markShown() { lock.lock(); shownAtMs = monoMs(); lock.unlock() }

    /// How long the card has been on screen; nil before it is drawn.
    var visibleMs: Double? {
        lock.lock(); defer { lock.unlock() }
        return shownAtMs.map { monoMs() - $0 }
    }

    init(title: String, detail: String, risk: String, onTimeout: String, timeoutMs: Double, highlight: CGRect?) {
        self.title = title
        self.detail = detail
        self.risk = risk
        self.onTimeout = onTimeout
        self.timeoutMs = timeoutMs
        self.highlight = highlight
    }

    /// First decision wins. Returns true if this call decided.
    func decide(_ d: String, via v: String, reason r: String? = nil) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if decision != nil { return false }
        decision = d
        via = v
        reason = r
        userActive = ReviewPolicy.userActive(kinds: activity, overflow: activityOverflow, via: v)
        sem.signal()
        return true
    }

    /// Real (untagged) input while the card is open. Ignored once decided.
    func noteActivity(_ kind: String) {
        lock.lock()
        defer { lock.unlock() }
        if decision != nil { return }
        if activity.count < ReviewState.maxActivity { activity.append(kind) } else { activityOverflow = true }
    }

    /// Whether the person has been seen so far (for the countdown note).
    var userActiveSoFar: Bool {
        lock.lock(); defer { lock.unlock() }
        if decision != nil { return userActive }
        return ReviewPolicy.userActive(kinds: activity, overflow: activityOverflow, via: nil)
    }

    var remainingFraction: Double {
        max(0, 1 - (monoMs() - opened) / timeoutMs)
    }
}

// MARK: - Views

final class CanvasView: NSView {
    /// Global top-left origin of the screen this canvas covers.
    var screenOrigin = CGPoint.zero
    var isMainScreen = false
    override var isFlipped: Bool { true }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    private func local(_ r: CGRect) -> CGRect {
        r.offsetBy(dx: -screenOrigin.x, dy: -screenOrigin.y)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()
        let m = Overlay.model
        for h in m.highlights { drawHighlight(h) }
        if let r = m.review, let hr = r.highlight {
            drawHighlight(HighlightItem(rect: hr, label: nil, style: r.risk == "high" ? "warn" : "target", expires: 0))
        }
        if isMainScreen {
            drawPlan(m.plan)
            drawCaptions(m.captions)
        }
    }

    private func color(_ style: String) -> NSColor {
        switch style {
        case "warn": return Look.warn
        case "info": return Look.neutral
        default: return Look.accent
        }
    }

    private func drawHighlight(_ h: HighlightItem) {
        let r = local(h.rect).insetBy(dx: -3, dy: -3)
        guard r.intersects(bounds) else { return }
        let c = color(h.style)
        let path = NSBezierPath(roundedRect: r, xRadius: 6, yRadius: 6)
        c.withAlphaComponent(0.10).setFill()
        path.fill()
        c.setStroke()
        path.lineWidth = 2
        path.stroke()
        if let label = h.label, !label.isEmpty {
            drawTag(label, at: CGPoint(x: r.minX, y: r.minY - 4), color: c, above: true)
        }
    }

    private func drawTag(_ text: String, at p: CGPoint, color: NSColor, above: Bool) {
        let s = NSAttributedString(string: String(text.prefix(80)), attributes: Look.attrs(11, .semibold, NSColor.black.withAlphaComponent(0.9)))
        let size = s.size()
        var r = CGRect(x: p.x, y: above ? p.y - size.height - 4 : p.y, width: size.width + 12, height: size.height + 4)
        if r.minY < 0 { r.origin.y = p.y + 6 }
        if r.maxX > bounds.maxX { r.origin.x = bounds.maxX - r.width - 4 }
        let path = NSBezierPath(roundedRect: r, xRadius: 4, yRadius: 4)
        color.setFill()
        path.fill()
        s.draw(at: CGPoint(x: r.minX + 6, y: r.minY + 2))
    }

    private func drawPlan(_ steps: [PlanStep]) {
        guard !steps.isEmpty else { return }
        let width: CGFloat = 300
        let lineH: CGFloat = 22
        let shown = Array(steps.prefix(12))
        let h = CGFloat(shown.count) * lineH + 34
        let top = Overlay.pillBottomLocal(for: self) + 10
        let r = CGRect(x: bounds.maxX - width - 16, y: top, width: width, height: h)
        Look.card(r)
        NSAttributedString(string: "Plan", attributes: Look.attrs(11, .semibold, Look.textDim)).draw(at: CGPoint(x: r.minX + 14, y: r.minY + 9))
        for (i, s) in shown.enumerated() {
            let y = r.minY + 28 + CGFloat(i) * lineH
            let mark = CGRect(x: r.minX + 14, y: y + 4, width: 10, height: 10)
            drawMark(s.state, in: mark)
            let color = s.state == "done" ? Look.textDim : (s.state == "failed" ? Look.danger : Look.text)
            let weight: NSFont.Weight = s.state == "doing" ? .semibold : .regular
            let text = NSAttributedString(string: s.text, attributes: Look.attrs(12.5, weight, color))
            text.draw(with: CGRect(x: r.minX + 32, y: y + 1, width: width - 46, height: lineH - 2),
                      options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        }
    }

    private func drawMark(_ state: String, in r: CGRect) {
        switch state {
        case "doing":
            let p = NSBezierPath(ovalIn: r)
            Look.accent.setFill()
            p.fill()
        case "done":
            let p = NSBezierPath()
            p.move(to: CGPoint(x: r.minX + 1, y: r.midY))
            p.line(to: CGPoint(x: r.minX + 4, y: r.maxY - 1))
            p.line(to: CGPoint(x: r.maxX, y: r.minY + 1))
            p.lineWidth = 1.8
            Look.ok.setStroke()
            p.stroke()
        case "failed":
            let p = NSBezierPath()
            p.move(to: CGPoint(x: r.minX + 1, y: r.minY + 1)); p.line(to: CGPoint(x: r.maxX - 1, y: r.maxY - 1))
            p.move(to: CGPoint(x: r.maxX - 1, y: r.minY + 1)); p.line(to: CGPoint(x: r.minX + 1, y: r.maxY - 1))
            p.lineWidth = 1.8
            Look.danger.setStroke()
            p.stroke()
        default:
            let p = NSBezierPath(ovalIn: r.insetBy(dx: 1, dy: 1))
            p.lineWidth = 1.2
            Look.textDim.setStroke()
            p.stroke()
        }
    }

    private func drawCaptions(_ caps: [CaptionItem]) {
        let shown = Array(caps.suffix(2))
        guard !shown.isEmpty else { return }
        let maxW = min(760, bounds.width * 0.6)
        var y = bounds.maxY - 72
        for c in shown.reversed() {
            let roleName = c.role == "user" ? "You" : (c.role == "status" ? "Status" : "Assistant")
            let role = NSAttributedString(string: roleName.uppercased(), attributes: Look.attrs(10, .semibold, c.role == "assistant" ? Look.accent : Look.textDim))
            let body = NSAttributedString(string: String(c.text.prefix(400)), attributes: Look.attrs(15, .regular, Look.text))
            let bodyRect = body.boundingRect(with: CGSize(width: maxW - 32, height: 200), options: [.usesLineFragmentOrigin])
            let h = ceil(bodyRect.height) + 38
            let w = max(ceil(bodyRect.width), role.size().width) + 32
            let r = CGRect(x: bounds.midX - w / 2, y: y - h, width: w, height: h)
            Look.card(r, radius: 12)
            role.draw(at: CGPoint(x: r.minX + 16, y: r.minY + 10))
            body.draw(with: CGRect(x: r.minX + 16, y: r.minY + 26, width: maxW - 32, height: 200), options: [.usesLineFragmentOrigin])
            y = r.minY - 8
        }
    }
}

final class PillView: NSView {
    var stopRect: CGRect {
        let r = bounds.insetBy(dx: 0.5, dy: 0.5)
        return CGRect(x: r.maxX - 64, y: r.minY + 5, width: 58, height: max(0, r.height - 10))
    }
    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    static func size(state: String, detail: String?) -> CGSize {
        let label = PillView.label(state, detail)
        let w = label.size().width
        return CGSize(width: ceil(w) + 22 + 14 + 70, height: 34)
    }

    static func label(_ state: String, _ detail: String?) -> NSAttributedString {
        let s = NSMutableAttributedString(string: state.prefix(1).uppercased() + state.dropFirst(), attributes: Look.attrs(13, .semibold))
        if let d = detail, !d.isEmpty {
            s.append(NSAttributedString(string: "  " + String(d.prefix(60)), attributes: Look.attrs(13, .regular, Look.textDim)))
        }
        return s
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()
        let st = Overlay.model.status
        let r = bounds.insetBy(dx: 0.5, dy: 0.5)
        Look.card(r, radius: r.height / 2)
        let dot = NSBezierPath(ovalIn: CGRect(x: 14, y: r.midY - 4, width: 8, height: 8))
        Look.stateColor(st.state).setFill()
        dot.fill()
        let label = PillView.label(st.state, st.detail)
        label.draw(at: CGPoint(x: 30, y: r.midY - label.size().height / 2))
        // Stop control.
        let stopped = Safety.shared.stopped
        let stopRect = self.stopRect
        let sp = NSBezierPath(roundedRect: stopRect, xRadius: stopRect.height / 2, yRadius: stopRect.height / 2)
        (stopped ? Look.textDim : Look.danger).withAlphaComponent(0.22).setFill()
        sp.fill()
        let sq = CGRect(x: stopRect.minX + 10, y: stopRect.midY - 4, width: 8, height: 8)
        (stopped ? Look.textDim : Look.danger).setFill()
        NSBezierPath(roundedRect: sq, xRadius: 1.5, yRadius: 1.5).fill()
        let t = NSAttributedString(string: "Stop", attributes: Look.attrs(12, .semibold, stopped ? Look.textDim : Look.text))
        t.draw(at: CGPoint(x: sq.maxX + 6, y: stopRect.midY - t.size().height / 2))
    }

    override func mouseDown(with event: NSEvent) {
        if isOurEvent(event) { return }   // the assistant cannot press its own controls
        let p = convert(event.locationInWindow, from: nil)
        if stopRect.contains(p) { Safety.shared.latchStop(source: "overlay") }
    }
}

final class ReviewView: NSView {
    var allowRect = CGRect.zero
    var denyRect = CGRect.zero
    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    static let width: CGFloat = 440

    static func height(_ r: ReviewState) -> CGFloat {
        let d = NSAttributedString(string: r.detail, attributes: Look.attrs(13))
        let dh = d.boundingRect(with: CGSize(width: width - 40, height: 160), options: [.usesLineFragmentOrigin]).height
        return 20 + 18 + 26 + min(160, ceil(dh)) + 18 + 20 + 34 + 22
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()
        guard let rv = Overlay.model.review else { return }
        let r = bounds.insetBy(dx: 0.5, dy: 0.5)
        Look.card(r, radius: 14)
        let riskColor = rv.risk == "high" ? Look.danger : Look.warn
        let riskText = NSAttributedString(string: rv.risk == "high" ? "HIGH RISK" : "NEEDS REVIEW", attributes: Look.attrs(10.5, .bold, riskColor))
        riskText.draw(at: CGPoint(x: 20, y: 18))
        let title = NSAttributedString(string: String(rv.title.prefix(120)), attributes: Look.attrs(16, .semibold))
        title.draw(with: CGRect(x: 20, y: 36, width: r.width - 40, height: 24), options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        let detail = NSAttributedString(string: String(rv.detail.prefix(800)), attributes: Look.attrs(13, .regular, Look.textDim))
        detail.draw(with: CGRect(x: 20, y: 64, width: r.width - 40, height: 160), options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        // Buttons.
        let by = r.maxY - 22 - 34
        denyRect = CGRect(x: 20, y: by, width: (r.width - 52) / 2, height: 34)
        allowRect = CGRect(x: denyRect.maxX + 12, y: by, width: denyRect.width, height: 34)
        let dp = NSBezierPath(roundedRect: denyRect, xRadius: 8, yRadius: 8)
        NSColor(calibratedWhite: 1, alpha: 0.10).setFill()
        dp.fill()
        let ap = NSBezierPath(roundedRect: allowRect, xRadius: 8, yRadius: 8)
        (rv.risk == "high" ? Look.danger : Look.accent).withAlphaComponent(0.85).setFill()
        ap.fill()
        drawButtonLabel("Deny", "esc", in: denyRect)
        drawButtonLabel("Allow", ReviewPolicy.allowButtonHint(risk: rv.risk, keysCaptured: rv.keysCaptured), in: allowRect)
        // How to answer: high risk is approved only by a click on Allow.
        let hint = NSAttributedString(string: ReviewPolicy.hint(risk: rv.risk, keysCaptured: rv.keysCaptured), attributes: Look.attrs(11.5, .medium, Look.textDim))
        hint.draw(at: CGPoint(x: 20, y: by - 20))
        // Countdown bar, plus what happens at zero.
        let frac = rv.remainingFraction
        let bar = CGRect(x: 20, y: r.maxY - 12, width: (r.width - 40) * frac, height: 3)
        riskColor.withAlphaComponent(0.8).setFill()
        NSBezierPath(roundedRect: bar, xRadius: 1.5, yRadius: 1.5).fill()
        let secs = Int(ceil(rv.timeoutMs * frac / 1000))
        let effective = ReviewPolicy.countdownEffective(risk: rv.risk, onTimeout: rv.onTimeout, userActiveSoFar: rv.userActiveSoFar)
        let note = NSAttributedString(string: "\(effective == "allow" ? "Allows" : "Denies") in \(secs)s", attributes: Look.attrs(10.5, .medium, Look.textDim))
        note.draw(at: CGPoint(x: r.maxX - 20 - note.size().width, y: 18))
    }

    private func drawButtonLabel(_ t: String, _ hint: String, in r: CGRect) {
        let a = NSMutableAttributedString(string: t, attributes: Look.attrs(13, .semibold))
        a.append(NSAttributedString(string: "  " + hint, attributes: Look.attrs(11, .regular, NSColor(calibratedWhite: 1, alpha: 0.6))))
        let s = a.size()
        a.draw(at: CGPoint(x: r.midX - s.width / 2, y: r.midY - s.height / 2))
    }

    override func mouseDown(with event: NSEvent) {
        if isOurEvent(event) { return }
        let p = convert(event.locationInWindow, from: nil)
        let onAllow = allowRect.contains(p)
        guard onAllow || denyRect.contains(p), let rv = Overlay.model.review else { return }
        // An Allow click in the first 600 ms is ignored (ReviewPolicy.clickDecision).
        if let d = ReviewPolicy.clickDecision(onAllow: onAllow, visibleMs: rv.visibleMs) {
            Overlay.resolveReview(d, via: "click")
        }
    }
}

// MARK: - The assistant's own cursor

/// Where the assistant is working, as a second cursor beside the person's: an arrow in its own colour with a few
/// words of what it is doing. It is a small window that is moved, so following it costs no full-screen drawing,
/// and it never moves the real cursor.
final class CursorView: NSView {
    static let tip = CGPoint(x: 6, y: 6)      // the arrow's point, from the window's top left
    var label = ""
    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    static func text(_ s: String) -> NSAttributedString {
        NSAttributedString(string: String(s.prefix(48)), attributes: Look.attrs(12, .semibold, NSColor.white))
    }
    static func size(_ label: String) -> CGSize {
        let w = label.isEmpty ? 0 : ceil(text(label).size().width) + 18
        return CGSize(width: max(40, 30 + w), height: 52)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()
        let t = CursorView.tip
        let a = NSBezierPath()
        a.move(to: t)
        for p in [(0.0, 21.0), (5.2, 16.4), (8.9, 24.6), (12.6, 23.0), (9.0, 15.0), (15.8, 14.6)] {
            a.line(to: CGPoint(x: t.x + p.0, y: t.y + p.1))
        }
        a.close()
        a.lineJoinStyle = .round
        NSGraphicsContext.saveGraphicsState()
        let sh = NSShadow()
        sh.shadowColor = NSColor.black.withAlphaComponent(0.45)
        sh.shadowBlurRadius = 4
        sh.shadowOffset = NSSize(width: 0, height: -1)
        sh.set()
        Look.accent.setFill()
        a.fill()
        NSGraphicsContext.restoreGraphicsState()
        NSColor.white.setStroke()
        a.lineWidth = 1.6
        a.stroke()
        guard !label.isEmpty else { return }
        let s = CursorView.text(label), z = s.size()
        let r = CGRect(x: t.x + 17, y: t.y + 20, width: ceil(z.width) + 16, height: ceil(z.height) + 6)
        Look.accent.setFill()
        NSBezierPath(roundedRect: r, xRadius: r.height / 2, yRadius: r.height / 2).fill()
        s.draw(at: CGPoint(x: r.minX + 8, y: r.minY + 3))
    }
}

// MARK: - A note on the screen

/// What the assistant has to say, written on the screen until the person closes it.
final class NoteView: NSView {
    static let width: CGFloat = 400
    private static let head: CGFloat = 40
    let scroll = NSScrollView()
    let body = NSTextView()
    override var isFlipped: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    var closeRect: CGRect { CGRect(x: 10, y: 9, width: 22, height: 22) }
    var copyRect: CGRect { CGRect(x: bounds.maxX - 62, y: 9, width: 52, height: 22) }
    private var copied = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        body.isEditable = false
        body.isSelectable = false
        body.drawsBackground = false
        body.textContainerInset = NSSize(width: 12, height: 2)
        body.isVerticallyResizable = true
        body.textContainer?.widthTracksTextView = true
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.scrollerStyle = .overlay
        scroll.documentView = body
        addSubview(scroll)
    }
    required init?(coder: NSCoder) { nil }

    static func styled(_ text: String) -> NSAttributedString {
        let ps = NSMutableParagraphStyle()
        ps.lineSpacing = 2
        ps.paragraphSpacing = 5
        return NSAttributedString(string: text, attributes: [.font: Look.font(14), .foregroundColor: Look.text, .paragraphStyle: ps])
    }

    /// The height the text wants, no more than `most`.
    static func height(_ text: String, most: CGFloat) -> CGFloat {
        let r = styled(text).boundingRect(with: CGSize(width: width - 36, height: 20_000), options: [.usesLineFragmentOrigin, .usesFontLeading])
        return min(most, ceil(r.height) + head + 22)
    }

    func set(_ text: String) {
        copied = false
        body.textStorage?.setAttributedString(NoteView.styled(text))
        scroll.frame = CGRect(x: 0, y: NoteView.head, width: bounds.width, height: max(0, bounds.height - NoteView.head - 10))
        body.frame = CGRect(x: 0, y: 0, width: scroll.contentSize.width, height: scroll.contentSize.height)
        body.sizeToFit()
        body.scroll(.zero)
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor.clear.setFill()
        dirtyRect.fill()
        let r = bounds.insetBy(dx: 0.5, dy: 0.5)
        NSColor(calibratedWhite: 0.07, alpha: 0.94).setFill()      // read for a while, so more solid than a caption
        let card = NSBezierPath(roundedRect: r, xRadius: 14, yRadius: 14)
        card.fill()
        Look.surfaceBorder.setStroke()
        card.stroke()
        NSColor(calibratedWhite: 1, alpha: 0.12).setFill()
        NSBezierPath(ovalIn: closeRect).fill()
        let x = NSBezierPath(), c = closeRect.insetBy(dx: 7.5, dy: 7.5)
        x.move(to: CGPoint(x: c.minX, y: c.minY)); x.line(to: CGPoint(x: c.maxX, y: c.maxY))
        x.move(to: CGPoint(x: c.maxX, y: c.minY)); x.line(to: CGPoint(x: c.minX, y: c.maxY))
        x.lineWidth = 1.6
        x.lineCapStyle = .round
        Look.text.setStroke()
        x.stroke()
        NSColor(calibratedWhite: 1, alpha: 0.12).setFill()
        NSBezierPath(roundedRect: copyRect, xRadius: 11, yRadius: 11).fill()
        let t = NSAttributedString(string: copied ? "Copied" : "Copy", attributes: Look.attrs(11, .semibold))
        t.draw(at: CGPoint(x: copyRect.midX - t.size().width / 2, y: copyRect.midY - t.size().height / 2))
    }

    override func mouseDown(with event: NSEvent) {
        if isOurEvent(event) { return }
        let p = convert(event.locationInWindow, from: nil)
        if closeRect.insetBy(dx: -5, dy: -5).contains(p) {
            Overlay.closeNote()
        } else if copyRect.insetBy(dx: -4, dy: -5).contains(p) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(body.string, forType: .string)
            copied = true
            needsDisplay = true
        }
    }
}

// MARK: - Controller

enum Overlay {
    final class Model {
        var status: (state: String, detail: String?) = ("idle", nil)
        var captions: [CaptionItem] = []
        var highlights: [HighlightItem] = []
        var pointer: PointerItem?
        var note: String?
        var plan: [PlanStep] = []
        var review: ReviewState?
    }

    // Main-thread state.
    static let model = Model()
    private static var canvases: [CGDirectDisplayID: (OverlayPanel, CanvasView)] = [:]
    private static var pill: (OverlayPanel, PillView)?
    private static var reviewPanel: (OverlayPanel, ReviewView)?
    private static var cursor: (OverlayPanel, CursorView)?
    private static var notePanel: (OverlayPanel, NoteView)?
    private static var timer: Timer?
    private static var canvasVisible = false

    // Cross-thread review flag.
    private static let reviewLock = NSLock()
    private static var openReview: ReviewState?

    static let levelCanvas = NSWindow.Level.statusBar.rawValue + 1
    // The stop control and review card sit above menus so they stay reachable.
    static let levelCursor = NSWindow.Level.popUpMenu.rawValue + 3
    static let levelPill = NSWindow.Level.popUpMenu.rawValue + 1
    static let levelReview = NSWindow.Level.popUpMenu.rawValue + 2

    static var reviewIsOpen: Bool {
        reviewLock.lock(); defer { reviewLock.unlock() }
        return openReview != nil
    }

    /// Call on main once NSApp is running.
    static func setup() {
        rebuildCanvases()
        NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) { _ in
            rebuildCanvases()
            Capturer.shared.invalidate()
            layoutPill()
            refresh()
        }
    }

    private static func mainScreen() -> NSScreen? {
        NSScreen.screens.first { displayID($0) == CGMainDisplayID() } ?? NSScreen.screens.first
    }

    private static func displayID(_ s: NSScreen) -> CGDirectDisplayID {
        (s.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value ?? 0
    }

    private static func rebuildCanvases() {
        for (_, c) in canvases { c.0.orderOut(nil) }
        canvases.removeAll()
        for s in NSScreen.screens {
            let id = displayID(s)
            let panel = OverlayPanel(frame: s.frame, level: levelCanvas, clickThrough: true)
            let view = CanvasView(frame: NSRect(origin: .zero, size: s.frame.size))
            view.screenOrigin = CGDisplayBounds(id).origin
            view.isMainScreen = id == CGMainDisplayID()
            panel.contentView = view
            canvases[id] = (panel, view)
        }
        canvasVisible = false
    }

    /// Bottom of the status pill in a canvas's local coordinates (plan sits below it).
    static func pillBottomLocal(for v: CanvasView) -> CGFloat {
        guard let s = mainScreen() else { return 40 }
        let menuBar = s.frame.maxY - s.visibleFrame.maxY
        return menuBar + 10 + 34
    }

    private static func hasCanvasContent() -> Bool {
        !model.captions.isEmpty || !model.highlights.isEmpty || !model.plan.isEmpty || model.review?.highlight != nil
    }

    /// Redraw everything synchronously; returns the draw time in ms.
    @discardableResult
    static func refresh() -> Double {
        let t0 = monoMs()
        expire()
        let show = hasCanvasContent()
        for (_, c) in canvases {
            if show {
                c.1.needsDisplay = true
                c.1.displayIfNeeded()
                if !canvasVisible { c.0.orderFrontRegardless() }
            } else if canvasVisible {
                c.0.orderOut(nil)
            }
        }
        if show && !canvasVisible { Capturer.shared.overlayGeneration += 1 }
        canvasVisible = show
        // Pill.
        if model.status.state != "idle" || Safety.shared.stopped {
            layoutPill()
            if let p = pill {
                p.1.needsDisplay = true
                p.1.displayIfNeeded()
                if !p.0.isVisible {
                    p.0.orderFrontRegardless()
                    Capturer.shared.overlayGeneration += 1
                }
            }
        } else {
            pill?.0.orderOut(nil)
        }
        layoutCursor()
        // Review.
        if let rv = model.review {
            showReviewPanel(rv)
        } else {
            reviewPanel?.0.orderOut(nil)
        }
        scheduleTimer()
        recordVisibleWindows()
        return monoMs() - t0
    }

    /// Cocoa's bottom-left origin for a window whose top left is at a global top-left point.
    private static func origin(topLeft p: CGPoint, height: CGFloat) -> NSPoint {
        NSPoint(x: p.x, y: (NSScreen.screens.first?.frame.maxY ?? 0) - p.y - height)
    }

    private static func layoutCursor() {
        guard let p = model.pointer else {
            cursor?.0.orderOut(nil)
            return
        }
        let label = p.label ?? "", size = CursorView.size(label)
        let at = origin(topLeft: CGPoint(x: p.pt.x - CursorView.tip.x, y: p.pt.y - CursorView.tip.y), height: size.height)
        if cursor == nil {
            let panel = OverlayPanel(frame: NSRect(origin: at, size: size), level: levelCursor, clickThrough: true)
            let v = CursorView(frame: NSRect(origin: .zero, size: size))
            panel.contentView = v
            cursor = (panel, v)
        }
        guard let c = cursor else { return }
        if c.1.label != label || c.0.frame.size != size {
            c.1.label = label
            // keep the arrow's point where it is while the label's width changes
            let top = c.0.frame.maxY
            c.0.setFrame(NSRect(x: c.0.frame.minX, y: top - size.height, width: size.width, height: size.height), display: false)
            c.1.frame = NSRect(origin: .zero, size: size)
            c.1.needsDisplay = true
        }
        if !c.0.isVisible {
            c.0.setFrameOrigin(cursorHome ?? at)
            c.0.orderFrontRegardless()
            Capturer.shared.overlayGeneration += 1
        }
        guard cursorGoal != at else { return }
        cursorGoal = at
        cursorHome = at
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.18
            ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
            c.0.animator().setFrame(NSRect(origin: at, size: size), display: true)     // the origin alone does not animate
        }
    }
    private static var cursorGoal: NSPoint?
    private static var cursorHome: NSPoint?      // where it was last, so it comes back from there

    static func closeNote() {
        guard model.note != nil else { return }
        model.note = nil
        notePanel?.0.orderOut(nil)
        recordVisibleWindows()
        Hub.shared.emit("note_closed", [:])
    }

    private static func showNote(_ text: String) {
        guard let s = mainScreen() else { return }
        let vis = s.visibleFrame
        let h = NoteView.height(text, most: vis.height * 0.6), w = min(NoteView.width, vis.width - 32)
        let f = NSRect(x: vis.maxX - w - 16, y: vis.maxY - 56 - h, width: w, height: h)
        if notePanel == nil {
            let panel = OverlayPanel(frame: f, level: levelPill, clickThrough: false)
            let v = NoteView(frame: NSRect(origin: .zero, size: f.size))
            panel.contentView = v
            notePanel = (panel, v)
        }
        guard let n = notePanel else { return }
        n.0.setFrame(f, display: false)
        n.1.frame = NSRect(origin: .zero, size: f.size)
        n.1.set(text)
        if !n.0.isVisible {
            n.0.orderFrontRegardless()
            Capturer.shared.overlayGeneration += 1
        }
        recordVisibleWindows()
    }

    private static func layoutPill() {
        guard let s = mainScreen() else { return }
        let st = model.status
        let size = PillView.size(state: Safety.shared.stopped ? "stopped" : st.state, detail: st.detail)
        let menuBar = s.frame.maxY - s.visibleFrame.maxY
        let frame = NSRect(x: s.frame.midX - size.width / 2, y: s.frame.maxY - menuBar - 10 - size.height, width: size.width, height: size.height)
        if let p = pill {
            p.0.setFrame(frame, display: false)
            p.1.frame = NSRect(origin: .zero, size: frame.size)
        } else {
            let panel = OverlayPanel(frame: frame, level: levelPill, clickThrough: false)
            let v = PillView(frame: NSRect(origin: .zero, size: frame.size))
            panel.contentView = v
            pill = (panel, v)
        }
    }

    /// Window number of the lowest visible overlay window (capture fallback).
    /// Thread-safe snapshot.
    private static let windowNumLock = NSLock()
    private static var visibleWindowNumbers: [Int] = []
    static func lowestWindowNumber() -> Int? {
        windowNumLock.lock(); defer { windowNumLock.unlock() }
        return visibleWindowNumbers.first
    }
    private static func recordVisibleWindows() {
        var nums: [Int] = []
        for (_, c) in canvases where c.0.isVisible { nums.append(c.0.windowNumber) }
        if let p = pill, p.0.isVisible { nums.append(p.0.windowNumber) }
        if let r = reviewPanel, r.0.isVisible { nums.append(r.0.windowNumber) }
        if let n = notePanel, n.0.isVisible { nums.append(n.0.windowNumber) }
        if let c = cursor, c.0.isVisible { nums.append(c.0.windowNumber) }
        windowNumLock.lock(); visibleWindowNumbers = nums; windowNumLock.unlock()
    }

    /// Stop-control rect in global top-left points (for clients and tests).
    static func stopRectGlobal() -> [Double]? {
        guard let p = pill, p.0.isVisible, let s = NSScreen.screens.first else { return nil }
        let wf = p.0.frame
        let r = p.1.stopRect
        let primaryTop = s.frame.maxY
        let x = wf.minX + r.minX
        let y = (primaryTop - wf.maxY) + r.minY
        return [Double(x), Double(y), Double(r.width), Double(r.height)]
    }

    /// Allow/deny button rects in global top-left points.
    private static func reviewButtonsGlobal() -> JSON {
        guard let p = reviewPanel, let s = NSScreen.screens.first else { return [:] }
        let wf = p.0.frame
        func g(_ r: CGRect) -> [Double] {
            [Double(wf.minX + r.minX), Double(s.frame.maxY - wf.maxY + r.minY), Double(r.width), Double(r.height)]
        }
        return ["allow_rect": g(p.1.allowRect), "deny_rect": g(p.1.denyRect)]
    }

    private static func showReviewPanel(_ rv: ReviewState) {
        guard let s = mainScreen() else { return }
        let h = ReviewView.height(rv)
        var frame = NSRect(x: s.frame.midX - ReviewView.width / 2, y: s.frame.midY - h / 2 + 80, width: ReviewView.width, height: h)
        if let hl = rv.highlight {
            // Keep the card off the thing it asks about.
            let primaryTop = NSScreen.screens.first?.frame.maxY ?? s.frame.maxY
            let hlNS = NSRect(x: hl.minX, y: primaryTop - hl.maxY, width: hl.width, height: hl.height)
            if frame.intersects(hlNS.insetBy(dx: -12, dy: -12)) {
                let below = hlNS.minY - 16 - h
                frame.origin.y = below > s.visibleFrame.minY ? below : min(s.visibleFrame.maxY - h, hlNS.maxY + 16)
            }
        }
        if let p = reviewPanel {
            if p.0.frame != frame { p.0.setFrame(frame, display: false); p.1.frame = NSRect(origin: .zero, size: frame.size) }
            p.1.needsDisplay = true
            p.1.displayIfNeeded()
            if !p.0.isVisible { p.0.orderFrontRegardless() }
        } else {
            let panel = OverlayPanel(frame: frame, level: levelReview, clickThrough: false)
            let v = ReviewView(frame: NSRect(origin: .zero, size: frame.size))
            panel.contentView = v
            reviewPanel = (panel, v)
            v.displayIfNeeded()
            panel.orderFrontRegardless()
            Capturer.shared.overlayGeneration += 1
        }
    }

    private static func expire() {
        let now = monoMs()
        model.captions.removeAll { $0.expires <= now }
        model.highlights.removeAll { $0.expires > 0 && $0.expires <= now }
        if let p = model.pointer, p.expires > 0, p.expires <= now { model.pointer = nil }
    }

    private static func scheduleTimer() {
        let needs = !model.captions.isEmpty || model.highlights.contains { $0.expires > 0 } || (model.pointer?.expires ?? 0) > 0 || model.review != nil
        if needs && timer == nil {
            let t = Timer(timeInterval: 0.1, repeats: true) { _ in
                refresh()
            }
            RunLoop.main.add(t, forMode: .common)
            timer = t
        } else if !needs, let t = timer {
            t.invalidate()
            timer = nil
        }
    }

    // MARK: wire methods (called off main)

    static func status(_ p: Params) throws -> JSON {
        let state = try p.oneOf("state", ["idle", "listening", "thinking", "acting", "paused", "review", "stopped", "error"]) ?? "idle"
        let detail = try p.string("detail")
        return onMain {
            model.status = (state, detail.map { String($0.prefix(120)) })
            let ms = refresh()
            var r: JSON = ["ok": true, "draw_ms": round3(ms)]
            if let sr = stopRectGlobal() { r["stop_rect"] = sr }
            return r
        }
    }

    static func caption(_ p: Params) throws -> JSON {
        let text = try p.reqString("text")
        let role = try p.oneOf("role", ["assistant", "user", "status"], default: "assistant") ?? "assistant"
        let ttl = try p.double("ttl_ms") ?? min(10_000, 2500 + Double(text.count) * 55)
        guard ttl > 0, ttl <= 120_000 else { throw badRequest("ttl_ms must be within 1..120000") }
        return onMain {
            model.captions.append(CaptionItem(text: text, role: role, expires: monoMs() + ttl))
            if model.captions.count > 6 { model.captions.removeFirst(model.captions.count - 6) }
            return ["ok": true, "draw_ms": round3(refresh())]
        }
    }

    static func pointer(_ p: Params) throws -> JSON {
        let x = try p.reqDouble("x"), y = try p.reqDouble("y")
        let label = try p.string("label")
        let ttl = try p.double("ttl_ms") ?? 4000
        return onMain {
            model.pointer = PointerItem(pt: CGPoint(x: x, y: y), label: label, expires: ttl > 0 ? monoMs() + ttl : 0)
            return ["ok": true, "draw_ms": round3(refresh())]
        }
    }

    /// Writes a note on the screen, in place of the one there. It stays until the person closes it, or `text` is "".
    static func note(_ p: Params) throws -> JSON {
        let text = try p.string("text") ?? ""
        guard text.count <= 12_000 else { throw badRequest("a note holds at most 12000 characters") }
        return onMain {
            if text.isEmpty {
                closeNote()
            } else {
                model.note = text
                showNote(text)
            }
            return ["ok": true, "shown": model.note != nil]
        }
    }

    static func highlight(_ p: Params) throws -> JSON {
        guard let rects = try p.array("rects") else { throw badRequest("missing 'rects'") }
        guard rects.count <= 50 else { throw badRequest("at most 50 rects") }
        let style = try p.oneOf("style", ["target", "info", "warn"], default: "target") ?? "target"
        let ttl = try p.double("ttl_ms") ?? 4000
        var items: [HighlightItem] = []
        let expires = ttl > 0 ? monoMs() + ttl : 0
        for r in rects {
            let rp = Params(r)
            guard r is JSON else { throw badRequest("each rect must be an object {x, y, w, h, label?}") }
            let rect = CGRect(x: try rp.reqDouble("x"), y: try rp.reqDouble("y"), width: try rp.reqDouble("w"), height: try rp.reqDouble("h"))
            items.append(HighlightItem(rect: rect, label: try rp.string("label"), style: style, expires: expires))
        }
        return onMain {
            model.highlights = items
            return ["ok": true, "draw_ms": round3(refresh())]
        }
    }

    static func plan(_ p: Params) throws -> JSON {
        guard let steps = try p.array("steps") else { throw badRequest("missing 'steps'") }
        var out: [PlanStep] = []
        for s in steps.prefix(30) {
            let sp = Params(s)
            out.append(PlanStep(text: String(try sp.reqString("text").prefix(140)),
                                state: try sp.oneOf("state", ["todo", "doing", "done", "failed"], default: "todo") ?? "todo"))
        }
        return onMain {
            model.plan = out
            return ["ok": true, "draw_ms": round3(refresh())]
        }
    }

    static func clear(_ p: Params) -> JSON {
        onMain {
            model.captions.removeAll()
            model.highlights.removeAll()
            model.pointer = nil
            model.plan.removeAll()
            return ["ok": true, "draw_ms": round3(refresh())]
        }
    }

    static func review(_ p: Params) throws -> JSON {
        let title = try p.reqString("title")
        let detail = try p.string("detail") ?? ""
        let risk = try p.oneOf("risk", ["medium", "high"], default: "medium") ?? "medium"
        let timeout = try p.reqDouble("timeout_ms")
        guard timeout >= 1000, timeout <= 600_000 else { throw badRequest("timeout_ms must be within 1000..600000") }
        let onTimeout = try p.oneOf("on_timeout", ["deny", "allow"], default: "deny") ?? "deny"
        var hl: CGRect? = nil
        if let h = try p.numbers("highlight", count: 4) { hl = CGRect(x: h[0], y: h[1], width: h[2], height: h[3]) }
        let rv = ReviewState(title: title, detail: detail, risk: risk, onTimeout: onTimeout, timeoutMs: timeout, highlight: hl)

        reviewLock.lock()
        if openReview != nil {
            reviewLock.unlock()
            throw WireError("bad_request", "a review is already open")
        }
        openReview = rv
        reviewLock.unlock()

        let inputAtOpen = Safety.shared.lastUserInputMonoValue()
        // Return / Enter / Escape that were already down when the card
        // appeared never answer it (ReviewKeyTracker).
        var held: Set<Int64> = []
        for code in ReviewKeyCode.all {
            let k = CGKeyCode(code)
            if CGEventSource.keyState(.hidSystemState, key: k) || CGEventSource.keyState(.combinedSessionState, key: k) {
                held.insert(code)
            }
        }
        let keyLock = NSLock()
        var tracker = ReviewKeyTracker(risk: risk, heldAtOpen: held, lastInputBeforeOpenMs: inputAtOpen)
        // Gate first, then the swallowing tap, so no Return slips through
        // between the two.
        Safety.shared.reviewKeyGate = { input in
            keyLock.lock()
            let o = tracker.handle(input, nowMs: monoMs())
            keyLock.unlock()
            if let d = o.decision { resolveReview(d, via: "key") }
            return o
        }
        let swallowing = TapThread.shared.installReviewTap()
        // Without the swallowing tap a Return also reaches the app underneath:
        // it never approves, and the card says to click instead.
        keyLock.lock()
        tracker.keysCaptured = swallowing
        keyLock.unlock()
        rv.keysCaptured = swallowing
        let buttons: JSON = onMain {
            model.review = rv
            refresh()
            return reviewButtonsGlobal()
        }
        // The visible-time clock for Return starts once the card is drawn.
        keyLock.lock()
        tracker.shownAtMs = monoMs()
        keyLock.unlock()
        rv.markShown()
        var opened: JSON = ["title": title, "risk": risk, "timeout_ms": Int(timeout), "keys_captured": swallowing]
        for (k, v) in buttons { opened[k] = v }
        Hub.shared.emit("review_opened", opened)
        if Safety.shared.stopped { _ = rv.decide("deny", via: "api", reason: "stopped") }
        if rv.sem.wait(timeout: .now() + timeout / 1000) == .timedOut {
            _ = rv.decide("timeout", via: "timeout")
        }
        Safety.shared.reviewKeyGate = nil
        TapThread.shared.removeReviewTap()
        if rv.via == "click" || rv.via == "key" {
            Safety.shared.forgiveReviewAnswer(lastInputAtOpen: inputAtOpen)
        }
        reviewLock.lock()
        openReview = nil
        reviewLock.unlock()
        onMain {
            model.review = nil
            refresh()
        }
        let decision = rv.decision ?? "deny"
        let effective: String
        var reason = rv.reason
        if decision == "timeout" {
            let t = ReviewPolicy.timeoutOutcome(risk: risk, onTimeout: onTimeout, userActive: rv.userActive)
            effective = t.effective
            if reason == nil { reason = t.reason }
        } else {
            effective = decision
        }
        var res: JSON = ["decision": decision, "via": rv.via ?? "api", "effective": effective,
                         "ms": Int(monoMs() - rv.opened), "user_active": rv.userActive]
        if let r = reason { res["reason"] = r }
        Hub.shared.emit("review_closed", res)
        return res
    }

    /// Thread-safe. Real input from the person while a card is open (N2).
    static func noteReviewActivity(_ kind: String) {
        reviewLock.lock()
        let rv = openReview
        reviewLock.unlock()
        rv?.noteActivity(kind)
    }

    /// Thread-safe. Returns true if an open review was decided by this call.
    @discardableResult
    static func resolveReview(_ decision: String, via: String, reason: String? = nil) -> Bool {
        reviewLock.lock()
        let rv = openReview
        reviewLock.unlock()
        guard let r = rv else { return false }
        return r.decide(decision, via: via, reason: reason)
    }

    static func decide(_ p: Params) throws -> JSON {
        let d = try p.oneOf("decision", ["allow", "deny"]) ?? ""
        guard !d.isEmpty else { throw badRequest("missing 'decision'") }
        let via = try p.oneOf("via", ["api", "voice"], default: "api") ?? "api"
        guard resolveReview(d, via: via) else { throw WireError("not_found", "no review is open") }
        return ["ok": true]
    }

    // MARK: lifecycle hooks

    static func onStopLatched() {
        resolveReview("deny", via: "api", reason: "stopped")
        DispatchQueue.main.async {
            model.status = ("stopped", model.status.detail)
            refresh()
        }
    }

    static func onResumed() {
        DispatchQueue.main.async {
            if model.status.state == "stopped" { model.status = ("idle", nil) }
            refresh()
        }
    }

    /// Hide everything (EOF, signals). Safe from any thread.
    static func hideAll() {
        resolveReview("deny", via: "api", reason: "shutdown")
        onMain {
            model.captions.removeAll()
            model.highlights.removeAll()
            model.pointer = nil
            model.plan.removeAll()
            model.review = nil
            model.status = ("idle", nil)
            for (_, c) in canvases { c.0.orderOut(nil) }
            pill?.0.orderOut(nil)
            reviewPanel?.0.orderOut(nil)
            timer?.invalidate()
            timer = nil
            canvasVisible = false
        }
    }
}
