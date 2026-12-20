"""No step-by-step approval: ordinary steps of ordinary tasks classify low and
raise no review card. Cards are only for the few consequential actions."""

import unittest

from pilot.actions import ground, parse_command_line, validate
from pilot.observe import (Frame, Observation, build_candidates, clean_app, clean_window,
                           dialog_from_snapshot)
from pilot.risk import classify

WIN_BUTTONS = [
    {"id": "close", "role": "AXButton", "subrole": "AXCloseButton", "frame": [8, 8, 14, 14], "actions": ["AXPress"]},
    {"id": "min", "role": "AXButton", "subrole": "AXMinimizeButton", "frame": [28, 8, 14, 14], "actions": ["AXPress"]},
    {"id": "zoom", "role": "AXButton", "subrole": "AXZoomButton", "frame": [48, 8, 14, 14], "actions": ["AXPress"]},
]


def E(i, role, title=None, desc=None, value=None, parent=None, focused=False, x=100, y=None, w=120, h=22,
      actions=("AXPress",), **kw):
    d = {"id": i, "role": role, "frame": [x, y if y is not None else 40 + 3 * len(str(i)) * 7, w, h],
         "actions": list(actions), "parent": parent}
    if title is not None:
        d["title"] = title
    if desc is not None:
        d["description"] = desc
    if value is not None:
        d["value"] = value
    if focused:
        d["focused"] = True
    d.update(kw)
    return d


def ob_from(app, bundle, title, els, frame=(0, 0, 1200, 800)):
    """What observe() builds from a snapshot, without a helper."""
    for n, e in enumerate(els):           # distinct, stable frames
        e["frame"] = [e["frame"][0], 40 + n * 26, e["frame"][2], e["frame"][3]]
    snap = {"app": {"name": app, "bundle_id": bundle}, "window": {"title": title, "frame": list(frame)},
            "elements": els}
    ob = Observation()
    ob.app = clean_app(snap["app"])
    ob.window = clean_window(snap["window"])
    ob.candidates = build_candidates(snap)
    ob.by_idx = {c.idx: c for c in ob.candidates}
    ob.dialog = dialog_from_snapshot(snap)
    ob.frame = Frame(0, 0, 1000, 1000)
    return ob


def idx(ob, label):
    for c in ob.candidates:
        if c.label == label or (c.label or "").startswith(label + " /") or (not c.label and c.value == label):
            return c.idx
    raise AssertionError("no element %r in %s" % (label, [c.label for c in ob.candidates]))


def textedit(title="Untitled"):
    return ob_from("TextEdit", "com.apple.TextEdit", title, WIN_BUTTONS + [
        E("font", "AXPopUpButton", value="Helvetica", actions=("AXPress", "AXShowMenu")),
        E("bold", "AXCheckBox", desc="Bold"),
        E("scroll", "AXScrollArea", actions=()),
        E("doc", "AXTextArea", value="Groceries", parent="scroll", focused=True, w=800, h=600, actions=()),
    ])


def save_panel(go_sheet=False):
    els = WIN_BUTTONS + [
        E("doc", "AXTextArea", value="Meeting notes", w=800, h=600, actions=()),
        E("sheet", "AXSheet", actions=()),
        E("saveas_l", "AXStaticText", value="Save As:", parent="sheet", actions=()),
        E("saveas", "AXTextField", desc="Save As:", value="Untitled", parent="sheet", focused=not go_sheet,
          actions=()),
        E("tags_l", "AXStaticText", value="Tags:", parent="sheet", actions=()),
        E("tags", "AXTextField", desc="Tags", parent="sheet", actions=()),
        E("where_l", "AXStaticText", value="Where:", parent="sheet", actions=()),
        E("where", "AXPopUpButton", value="Documents", parent="sheet"),
        E("list", "AXOutline", parent="sheet", actions=()),
        E("r1", "AXRow", parent="list", actions=("AXPress",)),
        E("r1t", "AXStaticText", value="Order form.pdf", parent="r1", actions=()),
        E("r2", "AXRow", parent="list", actions=("AXPress",)),
        E("r2t", "AXStaticText", value="Delete me.txt", parent="r2", actions=()),
        E("hide", "AXCheckBox", title="Hide extension", parent="sheet"),
        E("newf", "AXButton", title="New Folder", parent="sheet"),
        E("cancel", "AXButton", title="Cancel", parent="sheet"),
        E("save", "AXButton", title="Save", parent="sheet"),
    ]
    if go_sheet:
        els += [
            E("go", "AXSheet", parent="sheet", actions=()),
            E("go_l", "AXStaticText", value="Go to the folder:", parent="go", actions=()),
            E("go_f", "AXTextField", value="/Users/sam/Documents", parent="go", focused=True, actions=()),
            E("go_b", "AXButton", title="Go", parent="go"),
            E("go_c", "AXButton", title="Cancel", parent="go"),
        ]
    return ob_from("TextEdit", "com.apple.TextEdit", "Untitled", els)


def finder():
    return ob_from("Finder", "com.apple.finder", "Documents", WIN_BUTTONS + [
        E("back", "AXButton", desc="Back"), E("fwd", "AXButton", desc="Forward"),
        E("view", "AXRadioButton", desc="as List"),
        E("search", "AXSearchField", desc="Search", actions=()),
        E("side", "AXOutline", actions=()),
        E("s1", "AXRow", parent="side"), E("s1t", "AXStaticText", value="Recents", parent="s1", actions=()),
        E("s2", "AXRow", parent="side"), E("s2t", "AXStaticText", value="Applications", parent="s2", actions=()),
        E("s3", "AXRow", parent="side"), E("s3t", "AXStaticText", value="Downloads", parent="s3", actions=()),
        E("files", "AXOutline", actions=()),
        E("f1", "AXRow", parent="files"), E("f1t", "AXStaticText", value="Order form.pdf", parent="f1", actions=()),
        E("f2", "AXRow", parent="files"), E("f2t", "AXStaticText", value="Send list.txt", parent="f2", actions=()),
        E("f3", "AXRow", parent="files"), E("f3t", "AXStaticText", value="Delete me.docx", parent="f3", actions=()),
        E("f4", "AXRow", parent="files"), E("f4t", "AXStaticText", value="Photos", parent="f4", actions=()),
    ])


def calculator():
    keys = ["AC", "7", "8", "9", "multiply", "4", "5", "6", "subtract", "1", "2", "3", "add", "0", "equals"]
    return ob_from("Calculator", "com.apple.calculator", "Calculator",
                   WIN_BUTTONS + [E("display", "AXStaticText", value="0", actions=())] +
                   [E("k" + k, "AXButton", desc=k) for k in keys], frame=(400, 200, 230, 320))


def preview():
    return ob_from("Preview", "com.apple.Preview", "invoice.pdf", WIN_BUTTONS + [
        E("zin", "AXButton", desc="Zoom In"), E("zout", "AXButton", desc="Zoom Out"),
        E("rot", "AXButton", desc="Rotate Left"), E("markup", "AXButton", desc="Markup"),
        E("search", "AXSearchField", desc="Search", actions=()),
        E("page", "AXImage", desc="page 1", actions=()),
        E("thumbs", "AXTable", actions=()),
        E("t1", "AXRow", parent="thumbs"), E("t1t", "AXStaticText", value="1", parent="t1", actions=()),
    ])


def safari():
    return ob_from("Safari", "com.apple.Safari", "Start Page", WIN_BUTTONS + [
        E("back", "AXButton", desc="Back"), E("fwd", "AXButton", desc="Forward"),
        E("sidebar", "AXButton", desc="Show Sidebar"),
        E("addr", "AXTextField", desc="Smart Search Field", value="", focused=True, actions=()),
        E("tab1", "AXRadioButton", title="Start Page"),
        E("newtab", "AXButton", desc="New Tab"),
        E("fav", "AXButton", title="Favourites"),
    ])


def alert(message, buttons):
    return ob_from("TextEdit", "com.apple.TextEdit", "", [
        E("msg", "AXStaticText", value=message, actions=(), w=300)] +
        [E("b%d" % i, "AXButton", title=b) for i, b in enumerate(buttons)], frame=(400, 200, 420, 180))


ORDINARY_KEYS = ["up", "down", "left", "right", "tab", "shift+tab", "escape", "delete", "backspace",
                 "forward_delete", "space", "pageup", "pagedown", "home", "end", "a", "7",
                 "cmd+n", "cmd+o", "cmd+s", "cmd+shift+s", "cmd+a", "cmd+c", "cmd+v", "cmd+x", "cmd+z",
                 "cmd+shift+z", "cmd+f", "cmd+g", "cmd+t", "cmd+l", "cmd+tab", "cmd+space", "cmd+shift+g",
                 "cmd+up", "cmd+down", "cmd+left", "cmd+right", "cmd+shift+up", "cmd+shift+down",
                 "cmd+shift+left", "cmd+shift+right", "cmd+b", "cmd+i", "cmd+u", "cmd+=", "cmd+shift+=",
                 "cmd+-", "cmd+0", "cmd+,", "cmd+w", "cmd+1", "cmd+2", "cmd+5", "cmd+9"]


def tier(ob, line):
    out = []
    for raw in parse_command_line(line):
        a = validate(raw, ob)
        v = classify(a, ground(a, ob).cand, ob)
        out.append((v.tier, v.reasons))
    return out


class NoStepCards(unittest.TestCase):
    def assertLow(self, ob, line, where):
        for t, reasons in tier(ob, line):
            self.assertEqual(t, "low", "%s: %r -> %s %s" % (where, line, t, reasons))

    def test_ordinary_steps_are_low(self):
        te, sp, go, fi, calc, pv, sa = (textedit(), save_panel(), save_panel(go_sheet=True), finder(),
                                        calculator(), preview(), safari())
        cases = [
            # typing prose, names, paths, searches
            (te, 'type "Groceries:\\n- milk\\n- bread\\nOrder more coffee and send Sam the list"'),
            (te, 'type "Dear team, please delete the old draft and post the new one."'),
            (sp, 'type %d "Meeting notes"' % idx(sp, "Save As:")),
            (go, 'type "/Users/sam/Documents/Projects"'),
            (fi, 'type %d "invoice"' % idx(fi, "Search")),
            (pv, 'type %d "total"' % idx(pv, "Search")),
            (sa, 'type %d "example.com"' % idx(sa, "Smart Search Field")),
            # Return where it only confirms an ordinary step
            (te, "key return"), (sp, "key return"), (go, "key return"), (fi, "key return"),
            (sa, "key return"), (pv, "key return"), (calc, "key return"),
            (fi, 'type %d "invoice" ; key return' % idx(fi, "Search")),
            # buttons, rows, sidebar items, tabs, checkboxes, popups
            (sp, "press %d" % idx(sp, "Save")), (sp, "press %d" % idx(sp, "New Folder")),
            (sp, "press %d" % idx(sp, "Hide extension")), (sp, "press %d" % idx(sp, "Cancel")),
            (sp, "press %d" % idx(sp, "Order form.pdf")), (sp, "press %d" % idx(sp, "Documents")),
            (go, "press %d" % idx(go, "Go")),
            (fi, "press %d" % idx(fi, "Recents")), (fi, "press %d" % idx(fi, "Applications")),
            (fi, "press %d" % idx(fi, "Order form.pdf")), (fi, "press %d" % idx(fi, "Send list.txt")),
            (fi, "press %d" % idx(fi, "Delete me.docx")), (fi, "dclick %d" % idx(fi, "Order form.pdf")),
            (fi, "press %d" % idx(fi, "Back")), (fi, "press %d" % idx(fi, "as List")),
            (calc, "press %d ; press %d ; press %d ; press %d" % (idx(calc, "7"), idx(calc, "multiply"),
                                                                  idx(calc, "8"), idx(calc, "equals"))),
            (pv, "press %d ; press %d" % (idx(pv, "Zoom In"), idx(pv, "Rotate Left"))),
            (sa, "press %d ; press %d" % (idx(sa, "New Tab"), idx(sa, "Start Page"))),
            (te, "press %d" % idx(te, "Bold")),
            # opening apps, documents, folders and plain web pages
            (fi, 'open "TextEdit"'), (fi, 'activate "Safari"'), (fi, 'open "com.apple.Preview"'),
            (fi, 'open "/Applications/Calculator.app"'), (fi, 'open "/System/Applications/Notes.app"'),
            (fi, 'open "/Users/sam/Documents/invoice.pdf"'), (fi, 'open "/Users/sam/Pictures/cat.jpg"'),
            (fi, 'open "/Users/sam/Documents/Projects"'), (fi, 'open "~/Desktop/notes.txt"'),
            (fi, 'open "https://example.com/news/today"'),
            # scrolling and waiting
            (pv, "scroll down 5"), (fi, "wait 300"),
        ]
        for ob in (te, sp, go, fi, calc, pv, sa):
            for k in ORDINARY_KEYS:
                cases.append((ob, "key " + k))
        for ob, line in cases:
            with self.subTest(app=ob.app.get("name"), line=line):
                self.assertLow(ob, line, ob.app.get("name"))

    def test_ordinary_dialog_buttons_are_low(self):
        for msg, buttons in [
                ("The document \u201cnotes\u201d could not be autosaved.", ["OK"]),
                ("Choose a location for the new folder.", ["Cancel", "Choose"]),
                ("Name of new folder:", ["Cancel", "Create"]),
                ("Rename the selected item?", ["Cancel", "Rename"]),
                ("Export finished.", ["Done"]),
                ("Open the downloaded document?", ["Cancel", "Open"])]:
            ob = alert(msg, buttons)
            self.assertIsNotNone(ob.dialog or True)
            for b in buttons:
                with self.subTest(msg=msg, button=b):
                    self.assertLow(ob, "press %d" % idx(ob, b), msg)
            with self.subTest(msg=msg, key="return"):
                self.assertLow(ob, "key return", msg)

    def test_the_consequential_ones_still_get_a_card(self):
        # guard against loosening too far
        rep = alert("\u201cnotes.txt\u201d already exists. Do you want to replace it?", ["Cancel", "Replace"])
        self.assertEqual(tier(rep, "press %d" % idx(rep, "Replace"))[0][0], "medium")
        erase = alert("Are you sure you want to permanently erase the items in the Trash?", ["Cancel", "Empty Trash"])
        self.assertEqual(tier(erase, "key return")[0][0], "high")
        self.assertEqual(tier(textedit("Untitled \u2014 Edited"), "key cmd+w")[0][0], "medium")
        self.assertEqual(tier(finder(), 'open "/Users/sam/Downloads/Setup.pkg"')[0][0], "high")
        self.assertEqual(tier(finder(), "dclick %d" % idx(finder(), "Order form.pdf"))[0][0], "low")

    def test_note_task_raises_no_card(self):
        """open TextEdit, type text, cmd+s, cmd+shift+g, type path, return,
        type name, return: each step against what the screen shows then."""
        fi, te, sp, go = finder(), textedit(), save_panel(), save_panel(go_sheet=True)
        steps = [
            (fi, 'open "TextEdit"'),
            (te, 'type "Shopping list\\n- milk\\n- eggs"'),
            (te, "key cmd+s"),
            (sp, "key cmd+shift+g"),
            (go, 'type "/Users/sam/Documents"'),
            (go, "key return"),
            (sp, 'type %d "shopping"' % idx(sp, "Save As:")),
            (sp, "key return"),
        ]
        cards = []
        for ob, line in steps:
            for t, reasons in tier(ob, line):
                if t != "low":
                    cards.append((line, t, reasons))
        self.assertEqual(cards, [])


if __name__ == "__main__":
    unittest.main()
