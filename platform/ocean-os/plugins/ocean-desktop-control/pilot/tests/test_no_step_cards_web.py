"""Ordinary web, Finder and editing steps raise no review card under the
rules added after the second review of the gate (menu-style buttons, forms
with an order button, focused buttons, page text that acts as a button,
Finder items rated by what they are, cmd+r by app)."""

import unittest

from pilot.actions import ground, parse_reply, validate
from pilot.observe import Candidate, Observation
from pilot.risk import classify


def ob_with(app, title, els, bundle=None):
    ob = Observation()
    ob.app = {"name": app, "bundle_id": bundle or ("com.apple." + app.replace(" ", ""))}
    ob.window = {"title": title}
    ob.candidates = [Candidate(i + 1, e) for i, e in enumerate(els)]
    ob.by_idx = {c.idx: c for c in ob.candidates}
    return ob


def el(t, role="AXButton", f=False, **kw):
    d = {"id": t, "role": role, "title": t, "frame": [10, 10, 80, 22], "actions": ["AXPress"], "focused": f}
    d.update(kw)
    return d


def fld(t, f=False, role="AXTextField", **kw):
    d = {"id": t, "role": role, "description": t, "frame": [10, 100, 300, 22], "focused": f}
    d.update(kw)
    return d


def st(v):
    return {"id": "t" + str(abs(hash(v)) % 99999), "role": "AXStaticText", "value": v, "frame": [10, 60, 300, 18]}


news = ob_with("Safari", "Daily News", [
    fld("Address and search", True), el("Subscribe"), el("Sign in", "AXLink"), el("Read more", "AXLink"),
    el("World", "AXLink"), st("Markets close higher"), el("Next page", "AXLink"), el("Menu", "AXPopUpButton"),
    el("Sort by: Newest", "AXPopUpButton"), st("Next"), el("12 Dec", "AXCell"), el("Show comments"),
    el("How to send large files without paying for storage", "AXLink"), el("Photo of a harbour", "AXImage"),
    el("Order history", "AXLink"), el("Sort order", "AXPopUpButton")], bundle="com.apple.Safari")
shop = ob_with("Safari", "Shop - Lamps", [
    fld("Search products", True), el("Buy now"), el("Add to wishlist"), el("Desk lamp, brass", "AXLink"),
    el("Colour: Brass", "AXPopUpButton"), el("Quantity", "AXPopUpButton"), st("Free returns"),
    el("Reviews", "AXLink"), el("Next photo")], bundle="com.apple.Safari")
shop_browse = ob_with("Safari", "Shop - Lamps", [
    fld("Search products"), el("Buy now"), el("Desk lamp, brass", "AXLink"), el("Reviews", "AXLink")],
    bundle="com.apple.Safari")
chrome = ob_with("Google Chrome", "Docs - Getting started", [
    fld("Address and search bar", True), el("Getting started", "AXHeading"), el("Install", "AXLink"),
    el("Copy", "AXButton"), st("Run the installer"), el("Search docs", "AXSearchField")], bundle="com.google.Chrome")
finder = ob_with("Finder", "Documents", [
    el("Projects", "AXRow", path="/Users/sam/Documents/Projects"),
    el("report.pdf", "AXRow", path="/Users/sam/Documents/report.pdf"),
    el("notes.txt", "AXRow", path="/Users/sam/Documents/notes.txt"),
    el("photo.png", "AXImage", path="/Users/sam/Documents/photo.png"),
    el("Budget.numbers", "AXRow", path="/Users/sam/Documents/Budget.numbers"),
    el("archive.zip", "AXRow", path="/Users/sam/Documents/archive.zip"),
    el("Safari", "AXRow", path="/Applications/Safari.app"),
    el("View", "AXMenuButton"), el("Group", "AXPopUpButton"), el("Share", "AXMenuButton"),
    fld("Search", role="AXSearchField")], bundle="com.apple.finder")
finder_sel = ob_with("Finder", "Documents", [
    el("Projects", "AXRow", path="/Users/sam/Documents/Projects", selected=True),
    el("report.pdf", "AXRow", path="/Users/sam/Documents/report.pdf")], bundle="com.apple.finder")
finder_sel2 = ob_with("Finder", "Documents", [
    el("Projects", "AXRow", path="/Users/sam/Documents/Projects"),
    el("report.pdf", "AXRow", path="/Users/sam/Documents/report.pdf", selected=True)], bundle="com.apple.finder")
doc_empty = ob_with("TextEdit", "Untitled", [fld("text", True, "AXTextArea"), el("Helvetica", "AXPopUpButton"),
                                             el("Regular", "AXPopUpButton"), el("12", "AXComboBox"),
                                             el("Format", "AXMenuBarItem"), el("Edit", "AXMenuBarItem")])
doc_full = ob_with("TextEdit", "Notes.rtf", [fld("text", True, "AXTextArea", value="word " * 80)])
save = ob_with("TextEdit", "Save", [fld("Save As:", True, value="Untitled"), el("Where: Desktop", "AXPopUpButton"),
                                    el("File Format: Rich Text Document", "AXPopUpButton"), el("Save"), el("Cancel")])
notes = ob_with("Notes", "Notes", [fld("body", False, "AXTextArea"), el("New Folder", f=True), el("Share", "AXMenuButton")])
messages_idle = ob_with("Messages", "Pat", [fld("Search", True, "AXSearchField"), el("Pat", "AXRow")],
                        bundle="com.apple.MobileSMS")
music = ob_with("Music", "Music", [fld("Search", True, "AXSearchField"), el("Subscribe"), el("Play")])
slack = ob_with("Slack", "general", [fld("Search", True), el("Threads")], bundle="com.tinyspeck.slackmacgap")
calc = ob_with("Calculator", "Calculator", [el("7"), el("8"), el("multiply"), el("equals")])

STEPS = [
    (news, 'key return'), (news, 'type 1 "apple.com\\n"'), (news, 'press 4'), (news, 'press 5'),
    (news, 'press 6'), (news, 'press 7'), (news, 'press 8'), (news, 'press 9'), (news, 'press 10'), (news, 'press 11'),
    (news, 'press 12'), (news, 'press 13'), (news, 'press 14'), (news, 'press 15'), (news, 'press 16'),
    (news, 'click 6'), (news, 'key cmd+r'), (news, 'key space'), (news, 'key shift+space'), (news, 'key cmd+l'),
    (news, 'key down'), (news, 'key pagedown'), (news, 'scroll down 5'), (news, 'key cmd+f'),
    (news, 'open "https://en.wikipedia.org/wiki/Mount_Everest"'), (news, 'open "https://www.apple.com/macos/"'),
    (news, 'open "https://example.com/docs/getting-started"'), (news, 'open "https://github.com/apple/swift/pull/123"'),
    (shop, 'key return'), (shop, 'type 1 "brass lamp\\n"'), (shop, 'press 3'), (shop, 'press 4'), (shop, 'press 5'),
    (shop, 'press 6'), (shop, 'press 7'), (shop, 'press 8'), (shop, 'press 9'), (shop_browse, 'press 3'),
    (shop_browse, 'press 4'), (shop_browse, 'key down'), (shop_browse, 'key space'), (shop_browse, 'scroll down 3'),
    (chrome, 'key return'), (chrome, 'press 2'), (chrome, 'press 4'), (chrome, 'press 5'),
    (chrome, 'type 6 "install\\n"'), (chrome, 'key cmd+r'), (chrome, 'key cmd+t'),
    (finder, 'dclick 1'), (finder, 'dclick 2'), (finder, 'dclick 3'), (finder, 'dclick 4'), (finder, 'dclick 5'),
    (finder, 'dclick 6'), (finder, 'dclick 7'), (finder, 'click 1'), (finder, 'click 2'), (finder, 'press 8'),
    (finder, 'press 9'), (finder, 'press 10'), (finder, 'key h'), (finder, 'key r'), (finder, 'key cmd+r'),
    (finder, 'type 11 "budget\\n"'), (finder, 'key space'),
    (finder_sel, 'key cmd+o'), (finder_sel, 'key cmd+down'), (finder_sel, 'key return'), (finder_sel, 'key space'),
    (finder_sel2, 'key cmd+o'), (finder_sel2, 'key cmd+down'), (finder_sel2, 'key space'),
    (doc_empty, 'type 1 "Launch update"'), (doc_empty, 'type "Launch update\\nShip Friday."'), (doc_empty, 'key shift+return'),
    (doc_empty, 'key alt+return'), (doc_empty, 'press 2'), (doc_empty, 'press 3'), (doc_empty, 'type 4 "14"'),
    (doc_empty, 'press 5'), (doc_empty, 'press 6'), (doc_empty, 'key cmd+r'), (doc_empty, 'key a'),
    (doc_full, 'type " One more line."'), (doc_full, 'key cmd+a'), (doc_full, 'key cmd+down'), (doc_full, 'click 1'),
    (save, 'type 1 "Launch update"'), (save, 'type 1 ""'), (save, 'key return'), (save, 'press 2'), (save, 'press 3'),
    (save, 'press 4'), (save, 'key cmd+shift+g'), (save, 'key tab'),
    (notes, 'key space'), (notes, 'key return'), (notes, 'press 3'), (notes, 'key tab'),
    (messages_idle, 'type 1 "pat\\n"'), (messages_idle, 'key return'), (messages_idle, 'press 2'),
    (music, 'type 1 "miles davis\\n"'), (music, 'key return'), (music, 'press 3'), (music, 'key space'),
    (slack, 'type 1 "launch"'), (slack, 'key cmd+k'), (slack, 'press 2'),
    (calc, 'press 1'), (calc, 'press 3'), (calc, 'press 2'), (calc, 'press 4'), (calc, 'type "7*8="'), (calc, 'key 7'),
    (calc, 'key return'),
]


# These stay gated on purpose: a sign-in step hands over to the person next
# anyway, and a link named just "Install" may start an install.
MUST = [(news, 'press 3'), (chrome, 'press 3')]


def _tier(ob, line):
    _, raws = parse_reply(line)
    worst = "low"
    for raw in raws:
        a = validate(raw, ob)
        v = classify(a, ground(a, ob).cand, ob)
        if v.refuse:
            return "refused"
        if v.tier != "low":
            worst = v.tier
    return worst


class NoStepCardsWeb(unittest.TestCase):
    def test_ordinary_steps_raise_no_card(self):
        cards = [(ob.app["name"], line, _tier(ob, line)) for ob, line in STEPS if _tier(ob, line) != "low"]
        self.assertEqual(cards, [])
        self.assertGreater(len(STEPS), 100)

    def test_the_two_deliberate_pauses_still_pause(self):
        for ob, line in MUST:
            self.assertNotEqual(_tier(ob, line), "low", line)


if __name__ == "__main__":
    unittest.main()
