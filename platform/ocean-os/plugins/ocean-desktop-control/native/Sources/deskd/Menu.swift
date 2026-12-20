import Foundation
import AppKit
import ApplicationServices

/// The menu bar as commands: `menus` reads it, `menu_press` presses one item
/// with AXPress. Both walk the closed menus (menu bar item -> its AXMenu ->
/// AXMenuItem children) without opening anything on screen. Matching of
/// titles is MenuPolicy in Policy.swift.
enum Menus {
    static let itemAttrs: [String] = [
        kAXTitleAttribute, kAXEnabledAttribute, kAXChildrenAttribute,
        "AXMenuItemCmdChar", "AXMenuItemCmdModifiers", "AXMenuItemCmdVirtualKey",
        "AXMenuItemCmdGlyph", "AXMenuItemMarkChar",
    ]
    static let itemAttrsCF = itemAttrs as CFArray
    static let knownKeys = Set(Keys.named.keys)

    struct Item {
        let el: AXUIElement
        let title: String
        let enabled: Bool
        let shortcut: String?
        let modifiers: Int?
        let mark: String?
        let children: [AXUIElement]
    }

    /// One menu item (or menu bar item) in one round trip.
    static func readItem(_ el: AXUIElement) -> Item? {
        AXUIElementSetMessagingTimeout(el, AX.messagingTimeout)
        var out: CFArray?
        let err = AXUIElementCopyMultipleAttributeValues(el, itemAttrsCF, AXCopyMultipleAttributeOptions(rawValue: 0), &out)
        guard err == .success, let arr = out as? [AnyObject], arr.count == itemAttrs.count else { return nil }
        func v(_ i: Int) -> AnyObject? {
            let x = arr[i]
            if x is NSNull || AX.isAXError(x) { return nil }
            return x
        }
        let kids = ((v(2) as? [AnyObject]) ?? []).compactMap { AX.axElement($0) }
        let mark = (v(7) as? String).flatMap { $0.isEmpty ? nil : $0 }
        let mods = (v(4) as? NSNumber)?.intValue
        let shortcut = MenuPolicy.shortcut(char: v(3) as? String, modifiers: mods,
                                           virtualKey: (v(5) as? NSNumber)?.intValue, glyph: (v(6) as? NSNumber)?.intValue,
                                           knownKeys: knownKeys)
        return Item(el: el, title: (v(0) as? String) ?? "", enabled: (v(1) as? NSNumber)?.boolValue ?? true,
                    shortcut: shortcut, modifiers: mods, mark: mark, children: kids)
    }

    /// The items of the menu a menu bar item or menu item opens: the
    /// children of its AXMenu child. Separators (empty titles) are skipped.
    static func submenuItems(_ parent: Item) -> [Item]? {
        guard let menu = parent.children.first(where: { (AX.attr($0, kAXRoleAttribute) as? String) == "AXMenu" }) else { return nil }
        let kids = (AX.attr(menu, kAXChildrenAttribute) as? [AnyObject]) ?? []
        return kids.compactMap { AX.axElement($0) }.compactMap { readItem($0) }.filter { !isSeparator($0.title) }
    }

    static func isSeparator(_ title: String) -> Bool {
        title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    static func menuBarItems(_ pid: pid_t) throws -> [Item] {
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, AX.messagingTimeout)
        guard let bar = AX.axElement(AX.attr(app, kAXMenuBarAttribute)) else {
            throw WireError("not_found", "app \(pid) has no menu bar (or did not answer)")
        }
        let kids = (AX.attr(bar, kAXChildrenAttribute) as? [AnyObject]) ?? []
        return kids.compactMap { AX.axElement($0) }.compactMap { readItem($0) }.filter { !isSeparator($0.title) }
    }

    static func pidParam(_ p: Params) throws -> pid_t {
        guard let pid = try p.int("pid"), pid > 0 else { throw badRequest("missing or bad 'pid'") }
        guard NSRunningApplication(processIdentifier: pid_t(pid)) != nil else {
            throw WireError("not_found", "no running application with pid \(pid)")
        }
        return pid_t(pid)
    }

    // MARK: menus (read-only)

    static func list(_ p: Params) throws -> JSON {
        guard AXIsProcessTrusted() else { throw WireError("not_permitted", "Accessibility permission not granted") }
        let pid = try pidParam(p)
        let maxItems = min(2000, max(1, try p.int("max_items") ?? 400))
        // An app with a document open can take longer than the default to
        // walk; a caller that needs every menu (to resolve a command by
        // name) asks for more time. `titles_only` lists the menu names alone.
        let budgetMs = Double(min(2000, max(50, try p.int("max_ms") ?? 250)))
        let titlesOnly = try p.bool("titles_only") ?? false
        guard let r = axBounded(2.5, { Result { try walk(pid, maxItems: maxItems, budgetMs: budgetMs, titlesOnly: titlesOnly) } }) else {
            throw WireError("timeout", "the app did not answer accessibility queries within 2.5 s")
        }
        return try r.get()
    }

    /// Indices of items that are option-key alternates of a sibling with
    /// the same title (not the primary of their group).
    static func alternates(_ items: [Item]) -> Set<Int> {
        var groups: [String: [Int]] = [:]
        for (i, it) in items.enumerated() { groups[it.title, default: []].append(i) }
        var out = Set<Int>()
        for (_, ix) in groups where ix.count > 1 {
            let p = MenuPolicy.primary(modifiers: ix.map { items[$0].modifiers })
            for (k, i) in ix.enumerated() where k != p { if p != nil { out.insert(i) } }
        }
        return out
    }

    private static func entry(_ it: Item, alternate: Bool = false) -> JSON {
        var o: JSON = ["title": it.title, "enabled": it.enabled]
        if alternate { o["alternate"] = true }
        if let s = it.shortcut { o["shortcut"] = s }
        if let m = it.mark { o["mark"] = m }
        return o
    }

    private static func walk(_ pid: pid_t, maxItems: Int, budgetMs: Double, titlesOnly: Bool = false) throws -> JSON {
        let t0 = monoMs()
        var count = 0
        var truncated = false
        func spent() -> Bool { monoMs() - t0 > budgetMs }
        var menus: [JSON] = []
        outer: for top in try menuBarItems(pid) {
            if count >= maxItems || spent() { truncated = true; break }
            if titlesOnly { menus.append(["title": top.title, "items": [JSON]()]); continue }
            var items: [JSON] = []
            let level = submenuItems(top) ?? []
            let alts = alternates(level)
            for (i, it) in level.enumerated() {
                if count >= maxItems || spent() { truncated = true; menus.append(["title": top.title, "items": items]); break outer }
                count += 1
                var o = entry(it, alternate: alts.contains(i))
                if let sub = submenuItems(it) {
                    var subs: [JSON] = []
                    let subAlts = alternates(sub)
                    for (j, s) in sub.enumerated() {
                        if count >= maxItems { truncated = true; break }
                        count += 1
                        subs.append(entry(s, alternate: subAlts.contains(j)))
                    }
                    o["submenu"] = subs
                }
                items.append(o)
            }
            menus.append(["title": top.title, "items": items])
        }
        return ["menus": menus, "truncated": truncated, "ms": round1(monoMs() - t0)]
    }

    // MARK: menu_press (an input action, through the gate)

    struct Resolved {
        let item: Item
        let path: [String]
    }

    /// Walk `path` down the menu bar. Throws not_found (with the titles at
    /// the level that failed), ambiguous (with the titles that matched) or
    /// disabled (with the matched title).
    static func resolve(_ pid: pid_t, _ path: [String], exact: Bool) throws -> Resolved {
        var level = try menuBarItems(pid)
        var real: [String] = []
        for (i, want) in path.enumerated() {
            let last = i == path.count - 1
            let titles = level.map { $0.title }
            var m = MenuPolicy.match(want: want, titles: titles, last: last, exact: exact)
            if case .ambiguous(let hits) = m, Set(hits).count == 1 {
                // One title listed more than once: an item and its option-key
                // alternates. The primary one is meant.
                let ix = titles.indices.filter { titles[$0] == hits[0] }
                if let p = MenuPolicy.primary(modifiers: ix.map { level[$0].modifiers }) { m = .one(ix[p]) }
            }
            switch m {
            case .none:
                let place = real.isEmpty ? "the menu bar" : real.joined(separator: " > ")
                throw WireError("not_found", "no \(exact ? "exact " : "")item \"\(want)\" in \(place); it has: \(MenuPolicy.listText(titles))",
                                data: ["level": i, "candidates": Array(titles.prefix(40))])
            case .ambiguous(let hits):
                throw WireError("ambiguous", "\"\(want)\" matches \(hits.count) items: \(MenuPolicy.listText(hits))",
                                data: ["level": i, "matches": Array(hits.prefix(40))])
            case .one(let k):
                let it = level[k]
                real.append(it.title)
                let sub = submenuItems(it)
                if last {
                    if let sub = sub {
                        // Pressing a submenu's parent would only open it.
                        let subTitles = sub.map { $0.title }
                        throw WireError("not_found", "\"\(it.title)\" is a submenu; name an item in it; it has: \(MenuPolicy.listText(subTitles))",
                                        data: ["level": i + 1, "candidates": Array(subTitles.prefix(40))])
                    }
                    guard it.enabled else {
                        throw WireError("disabled", "\"\(real.joined(separator: " > "))\" is disabled right now",
                                        data: ["title": it.title, "path": real])
                    }
                    return Resolved(item: it, path: real)
                }
                guard let next = sub else {
                    throw WireError("not_found", "'\(real.joined(separator: " > "))' has no submenu",
                                    data: ["level": i + 1, "candidates": [String]()])
                }
                level = next
            }
        }
        throw badRequest("empty path")
    }

    static func press(_ p: Params) throws -> JSON {
        let pid = try pidParam(p)
        guard let path = try p.stringArray("path"), (2...3).contains(path.count),
              path.allSatisfy({ !isSeparator($0) && $0.count <= 200 }) else {
            throw badRequest("'path' must be 2 or 3 non-empty titles, e.g. [\"File\", \"Compress\"]")
        }
        let exact = try p.bool("exact") ?? false
        return try InputGate.shared.run(.ax) { ctx in
            try InputGate.shared.checkpoint(ctx)
            // Target check after the safety preflight, right before acting.
            try Acting.checkTarget(p, at: nil)
            if let want = try p.int("expect_pid"), want != Int(pid) {
                throw WireError("target_mismatch", "menu belongs to pid \(pid), not expect_pid \(want)")
            }
            guard let r = axBounded(2.5, { Result { try resolve(pid, path, exact: exact) } }) else {
                throw WireError("timeout", "the app did not answer accessibility queries within 2.5 s")
            }
            let found = try r.get()
            try InputGate.shared.checkpoint(ctx)
            AXUIElementSetMessagingTimeout(found.item.el, 1.0)
            let err = AXUIElementPerformAction(found.item.el, kAXPressAction as CFString)
            var out: JSON = ["title": found.item.title, "path": found.path]
            if let s = found.item.shortcut { out["shortcut"] = s }
            switch err {
            case .success:
                break
            case .cannotComplete:
                // Delivered, but the app did not answer within 1 s (a modal
                // panel it opened can do this). Not retried: it may have run.
                out["unconfirmed"] = true
            default:
                throw WireError(err == .actionUnsupported ? "bad_request" : "not_found", "AXPress on the menu item failed (\(err.rawValue))")
            }
            return out
        }
    }
}
