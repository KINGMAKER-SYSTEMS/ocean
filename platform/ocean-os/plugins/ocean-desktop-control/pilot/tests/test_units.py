import json
import os
import tempfile
import time
import unittest

from pilot.actions import InvalidAction, parse_reply, parse_uitars, validate, ground
from pilot.config import mesh_peers, parse_mesh_peers, resolve_models
from pilot.model import ActionScanner
from pilot.observe import Observation, build_candidates, Frame, signature_of
from pilot.risk import classify


def obs(elements, app="App", bundle="com.example.app", title="Window"):
    snap = {"app": {"name": app, "bundle_id": bundle}, "window": {"title": title},
            "elements": elements}
    ob = Observation()
    ob.app, ob.window = snap["app"], snap["window"]
    ob.candidates = build_candidates(snap, 120)
    ob.by_idx = {c.idx: c for c in ob.candidates}
    ob.frame = Frame(0, 0, 1000, 800)
    return ob


def el(i, role, title=None, desc=None, value=None, actions=("AXPress",), secure=False, focused=False,
       y=None, enabled=True):
    e = {"id": "e%d" % i, "role": role, "frame": [10, 10 + 30 * (i if y is None else y), 100, 20],
         "actions": list(actions), "enabled": enabled}
    if title:
        e["title"] = title
    if desc:
        e["description"] = desc
    if value is not None:
        e["value"] = value
    if secure:
        e["secure"] = True
        e["subrole"] = "AXSecureTextField"
    if focused:
        e["focused"] = True
    return e


# (description, elements, app, action, expected tier, expect refusal)
RISK_TABLE = [
    ("plain button", [el(1, "AXButton", "Sort by Size")], "Files", {"do": "press", "target": 1}, "low", False),
    ("sort order is not ordering", [el(1, "AXButton", "Sort Order")], "Files", {"do": "press", "target": 1}, "low", False),
    ("send", [el(1, "AXButton", "Send")], "Mail", {"do": "press", "target": 1}, "high", False),
    ("post", [el(1, "AXButton", "Post")], "Social", {"do": "click", "target": 1}, "high", False),
    ("delete permanently", [el(1, "AXButton", "Delete permanently")], "Files", {"do": "press", "target": 1}, "high", False),
    ("empty trash", [el(1, "AXMenuItem", "Empty Trash")], "Finder", {"do": "press", "target": 1}, "high", False),
    ("buy now", [el(1, "AXButton", "Buy Now")], "Shop", {"do": "press", "target": 1}, "high", False),
    ("place order", [el(1, "AXButton", "Place your order")], "Shop", {"do": "press", "target": 1}, "high", False),
    ("allow permission", [el(1, "AXButton", "Allow")], "App", {"do": "press", "target": 1}, "high", False),
    ("install", [el(1, "AXButton", "Install")], "Installer", {"do": "press", "target": 1}, "high", False),
    ("move to trash", [el(1, "AXButton", "Move to Trash")], "Files", {"do": "press", "target": 1}, "medium", False),
    ("replace in a find bar", [el(1, "AXButton", "Replace")], "Files", {"do": "press", "target": 1}, "low", False),
    ("replace all in a find bar", [el(1, "AXButton", "Replace All")], "Editor", {"do": "press", "target": 1}, "low", False),
    ("format menu", [el(1, "AXMenuBarItem", "Format")], "Editor", {"do": "press", "target": 1}, "low", False),
    ("forward button", [el(1, "AXButton", "Forward")], "Browser", {"do": "press", "target": 1}, "low", False),
    ("share menu button", [el(1, "AXMenuButton", "Share")], "Files", {"do": "press", "target": 1}, "low", False),
    ("share plain button", [el(1, "AXButton", "Share")], "Site", {"do": "press", "target": 1}, "medium", False),
    ("format disk", [el(1, "AXButton", "Format Disk")], "Disk Tool", {"do": "press", "target": 1}, "high", False),
    ("don't save", [el(1, "AXButton", "Don't Save")], "Editor", {"do": "press", "target": 1}, "medium", False),
    ("sign out", [el(1, "AXMenuItem", "Sign Out")], "App", {"do": "press", "target": 1}, "medium", False),
    ("setting toggle", [el(1, "AXCheckBox", "Show hidden files")], "System Settings", {"do": "click", "target": 1}, "medium", False),
    ("type in search", [el(1, "AXSearchField", desc="Search", actions=())], "App", {"do": "type", "target": 1, "text": "cats"}, "low", False),
    ("type password field (secure)", [el(1, "AXTextField", desc="Password", actions=(), secure=True)], "App", {"do": "type", "target": 1, "text": "x"}, "high", True),
    ("type into focused secure field", [el(1, "AXTextField", desc="Password", actions=(), secure=True, focused=True)], "App", {"do": "type", "text": "x"}, "high", True),
    ("type into api key field", [el(1, "AXTextField", desc="API key", actions=())], "App", {"do": "type", "target": 1, "text": "abc"}, "high", False),
    ("type a secret-looking token", [el(1, "AXTextField", desc="Notes", actions=())], "App", {"do": "type", "target": 1, "text": "sk-abcdefghijklmnopqrstuv"}, "high", False),
    ("shell command with newline", [el(1, "AXTextArea", desc="shell", actions=(), focused=True)], "Terminal", {"do": "type", "text": "ls\n"}, "high", False),
    ("shell text without return", [el(1, "AXTextArea", desc="shell", actions=(), focused=True)], "Terminal", {"do": "type", "text": "ls -la"}, "low", False),
    ("return in terminal", [el(1, "AXTextArea", desc="shell", actions=(), focused=True)], "Terminal", {"do": "key", "combo": "return"}, "high", False),
    ("return in message field", [el(1, "AXTextField", desc="Message", actions=(), focused=True)], "Chat", {"do": "key", "combo": "return"}, "high", False),
    ("return in plain field", [el(1, "AXTextField", desc="Name", actions=(), focused=True)], "App", {"do": "key", "combo": "return"}, "low", False),
    ("cmd+delete", [el(1, "AXRow", "file")], "Finder", {"do": "key", "combo": "cmd+delete"}, "medium", False),
    ("cmd+option+delete", [el(1, "AXRow", "file")], "Finder", {"do": "key", "combo": "cmd+alt+delete"}, "high", False),
    ("cmd+q", [el(1, "AXRow", "file")], "App", {"do": "key", "combo": "cmd+q"}, "medium", False),
    ("cmd+s", [el(1, "AXRow", "file")], "App", {"do": "key", "combo": "cmd+s"}, "low", False),
    ("open installer", [el(1, "AXRow", "file")], "App", {"do": "open", "app": "/tmp/thing.pkg"}, "high", False),
    ("open app", [el(1, "AXRow", "file")], "App", {"do": "open", "app": "TextEdit"}, "low", False),
    ("scroll", [el(1, "AXRow", "file")], "App", {"do": "scroll", "dy": 3}, "low", False),
    ("model raises", [el(1, "AXButton", "Next")], "App", {"do": "press", "target": 1, "risk": "high"}, "high", False),
    ("model cannot lower", [el(1, "AXButton", "Send")], "Mail", {"do": "press", "target": 1, "risk": "low"}, "high", False),
    ("permission prompt refused", [el(1, "AXStaticText", "\u201cApp\u201d would like to access your contacts", actions=()),
                                   el(2, "AXButton", "OK")], "UserNotificationCenter",
     {"do": "press", "target": 2}, "high", True),
    ("security agent refused", [el(1, "AXButton", "Modify Settings")], "SecurityAgent",
     {"do": "press", "target": 1}, "high", True),
]


class RiskTable(unittest.TestCase):
    def test_table(self):
        for name, els, app, raw, tier, refuse in RISK_TABLE:
            with self.subTest(name):
                ob = obs(els, app=app)
                a = validate(raw, ob)
                g = ground(a, ob)
                v = classify(a, g.cand, ob)
                self.assertEqual(v.tier, tier, "%s: %r" % (name, v))
                self.assertEqual(bool(v.refuse), refuse, "%s: %r" % (name, v))


class Parsing(unittest.TestCase):
    def setUp(self):
        self.ob = obs([el(1, "AXButton", "OK"), el(2, "AXTextField", desc="Name", actions=())])

    def test_plain(self):
        say, acts = parse_reply('{"say":"hi","actions":[{"do":"press","target":1}]}')
        self.assertEqual(say, "hi")
        self.assertEqual(acts, [{"do": "press", "target": 1}])

    def test_fence_and_trailing_text(self):
        say, acts = parse_reply('```json\n{"actions":[{"do":"key","combo":"cmd+s"}]}\n```\nhope that helps')
        self.assertEqual(acts[0]["combo"], "cmd+s")
        # JSON after prose is text quoted in a sentence, not a reply
        with self.assertRaises(InvalidAction):
            parse_reply('Here you go:\n```json\n{"actions":[{"do":"key","combo":"cmd+s"}]}\n```\nhope that helps')

    def test_single_action_without_array(self):
        _, acts = parse_reply('{"do":"click","target":{"x":10,"y":20}}')
        a = validate(acts[0], self.ob)
        self.assertEqual(a.point, (10.0, 20.0))

    def test_think_block_ignored(self):
        _, acts = parse_reply('<think>maybe {"do":"press","target":9}</think>{"actions":[{"do":"done","summary":"x"}]}')
        self.assertEqual(acts[0]["do"], "done")

    def test_uitars(self):
        acts = parse_uitars("Thought: click it\nAction: click(start_box='(120,340)')")
        self.assertEqual(acts[0], {"do": "click", "target": {"x": 120.0, "y": 340.0}})
        acts = parse_uitars("Action: type(content='hello\\n')")
        self.assertEqual(acts[0], {"do": "type", "text": "hello\n"})
        acts = parse_uitars("Action: hotkey(key='cmd s')")
        self.assertEqual(validate(acts[0], self.ob).combo, "cmd+s")

    def test_garbage(self):
        with self.assertRaises(InvalidAction):
            parse_reply("I think we should click the button")

    def test_strict_validation(self):
        bad = [{"do": "fly"}, {"do": "press"}, {"do": "press", "target": 99},
               {"do": "click", "target": {"x": 2000, "y": 1}}, {"do": "type", "text": ""},
               {"do": "type", "text": "x" * 2001}, {"do": "key", "combo": "cmd+banana"},
               {"do": "ask"}, {"do": "drag", "target": 1}, {"do": "press", "target": 1, "risk": "huge"}]
        for b in bad:
            with self.subTest(b=b):
                with self.assertRaises(InvalidAction):
                    validate(b, self.ob)

    def test_aliases_and_normalising(self):
        self.assertEqual(validate({"do": "hotkey", "keys": ["Command", "Shift", "T"]}, self.ob).combo, "cmd+shift+t")
        self.assertEqual(validate({"do": "tap", "target": "1"}, self.ob).do, "click")
        self.assertEqual(validate({"do": "wait", "ms": 99999}, self.ob).ms, 5000)


class Scanner(unittest.TestCase):
    def test_actions_emitted_as_they_close(self):
        sc = ActionScanner()
        text = '{"say":"ok {x}","actions":[{"do":"press","target":1},{"do":"type","text":"a}b"}]} tail {'
        got = []
        for ch in text:
            for ev in sc.feed(ch):
                got.append((ev[0], len(sc.raw)))
        kinds = [k for k, _ in got]
        self.assertEqual(kinds, ["say", "action", "action", "top"])
        # first action is available long before the end of the object
        self.assertLess(got[1][1], text.index("type"))

    def test_json_inside_prose_is_not_a_reply(self):
        sc = ActionScanner()
        evs = sc.feed('note {not json} then {"actions":[{"do":"done"}]}')
        self.assertEqual(evs, [])
        sc = ActionScanner()
        evs = sc.feed('```json\n{"actions":[{"do":"done"}]}')
        self.assertEqual([e[0] for e in evs], ["action", "top"])


class Candidates(unittest.TestCase):
    def test_priority_and_cap(self):
        els = [el(i, "AXButton", "b%d" % i) for i in range(200)]
        els.append(el(500, "AXTextField", desc="focused", actions=(), focused=True, y=300))
        els.append({"id": "z", "role": "AXButton", "title": "zero", "frame": [0, 0, 0, 0]})
        snap = {"elements": els}
        c = build_candidates(snap, 50)
        self.assertEqual(len(c), 50)
        self.assertTrue(any(x.focused for x in c))
        self.assertFalse(any(x.label == "zero" for x in c))
        self.assertEqual([x.idx for x in c], list(range(1, 51)))

    def test_secure_value_never_shown(self):
        ob = obs([el(1, "AXTextField", desc="Password", value="hunter2", actions=(), secure=True)])
        self.assertNotIn("hunter2", ob.to_text([], False))
        self.assertIn("secure", ob.to_text([], False))

    def test_point_mapping_and_snap(self):
        ob = obs([el(1, "AXButton", "OK")])
        ob.frame = Frame(100, 50, 500, 400, 2.0, 2.0)   # image px -> points
        x, y = ob.frame.to_screen(500, 500)
        self.assertEqual((x, y), (100 + 250 * 2.0, 50 + 200 * 2.0))
        ob.frame = Frame(0, 0, 1000, 800)
        a = validate({"do": "click", "target": {"x": 50, "y": 62}}, ob)  # inside OK's frame
        g = ground(a, ob)
        self.assertIsNotNone(g.cand)
        self.assertEqual(g.cand.label, "OK")


class Config(unittest.TestCase):
    def test_mesh_parse(self):
        self.assertEqual(parse_mesh_peers("a=http://h1:1,b=http://h2:2"),
                         {"a": "http://h1:1", "b": "http://h2:2"})
        self.assertEqual(parse_mesh_peers("# c\nexport OCEAN_MESH_PEERS=\"x=http://q:9\"\n"),
                         {"x": "http://q:9"})

    def test_resolution_order(self):
        env = {"OCEAN_MESH_PEERS": "box=http://peer:8000", "DESKTOP_PILOT_MODEL_PEER": "box"}
        self.assertEqual(resolve_models(None, None, None, None, env=env, mesh_file="/nonexistent")["url"],
                         "http://peer:8000")
        env["DESKTOP_PILOT_MODEL_URL"] = "http://envurl:1"
        self.assertEqual(resolve_models(None, None, None, None, env=env)["url"], "http://envurl:1")
        self.assertEqual(resolve_models("http://cli:2", None, None, None, env=env)["url"], "http://cli:2")

    def test_mesh_file_read_only(self):
        d = tempfile.mkdtemp()
        p = os.path.join(d, "mesh.env")
        with open(p, "w") as fh:
            fh.write("m=http://mm:3\n")
        before = os.stat(p).st_mtime
        self.assertEqual(mesh_peers({}, p), {"m": "http://mm:3"})
        self.assertEqual(os.stat(p).st_mtime, before)


class ScrolledPage(unittest.TestCase):
    def test_the_list_says_which_way_a_page_goes_on(self):
        from pilot.observe import observe

        class Client(object):
            def call(self, method, params=None, timeout=None):
                return {"app": {"name": "Browser", "pid": 1}, "window": {"title": "Guide", "frame": [0, 0, 900, 700]},
                        "elements": [{"id": "h", "role": "AXHeading", "title": "Section 7", "frame": [10, 80, 500, 20]}],
                        "scrolled_out": {"above": 5, "below": 0}} if method == "ax_snapshot" else {}
        text = observe(Client(), "ax", 120, 0, False, False, None, None).to_text([], show_apps=False)
        self.assertIn("The page goes on above: scroll", text)


class WaitingConnection(unittest.TestCase):
    def test_one_the_server_has_dropped_is_replaced_and_the_request_still_answered(self):
        import http.client
        import socket
        import time as _time
        from pilot.model import SPARE_S, ModelCall, ModelClient
        from pilot.tests.helpers import FakeModel, chunks
        srv = FakeModel(lambda body, idx, s: chunks("ready"))
        dead = socket.socket()
        dead.bind(("127.0.0.1", 0))
        dead.listen(1)
        try:
            c = ModelClient(srv.url, "m", None, 3.0, 10.0, 50)
            conn = http.client.HTTPConnection("127.0.0.1", dead.getsockname()[1], timeout=3)
            conn.connect()
            dead.accept()[0].close()                    # hung up while it waited
            c._spare = (conn, _time.monotonic())
            call = ModelCall()
            self.assertEqual("".join(c.stream([{"role": "user", "content": "hi"}], call)), "ready")
            self.assertEqual(len(srv.requests), 1)      # asked once, not twice
            c._spare = (http.client.HTTPConnection("127.0.0.1", 1), _time.monotonic() - SPARE_S - 1)
            self.assertIsNone(c._take_spare())          # too old to trust
        finally:
            dead.close()
            srv.close()


class NoPrivateHosts(unittest.TestCase):
    def test_no_hardcoded_hosts(self):
        import re
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        pat = re.compile(r"\b(?!127\.0\.0\.1\b)(?:\d{1,3}\.){3}\d{1,3}\b")
        for dp, _, files in os.walk(root):
            for f in files:
                if f.endswith(".py"):
                    with open(os.path.join(dp, f)) as fh:
                        for n, line in enumerate(fh, 1):
                            if "re.compile" in line:
                                continue
                            self.assertIsNone(pat.search(line), "%s:%d" % (f, n))


if __name__ == "__main__":
    unittest.main()


def g(i, role, title=None, value=None, parent=None, frame=None, actions=("AXPress",)):
    """An element with its own frame and parent, for laying out a table."""
    e = {"id": "e%d" % i, "role": role, "frame": list(frame or [0, 0, 10, 10]), "actions": list(actions), "enabled": True}
    if title:
        e["title"] = title
    if value is not None:
        e["value"] = value
    if parent is not None:
        e["parent"] = "e%d" % parent
    return e


class TableGrid(unittest.TestCase):
    """A spreadsheet's cells are named by their place, a blank sheet stays
    short, and a list's rows of cells are left as they were."""

    def sheet(self, rows, cols, data):
        return self._sheet(rows, cols, data)

    @staticmethod
    def _sheet(rows, cols, data):
        els = [g(1, "AXTable", title="Table 1, %d rows, %d columns" % (rows, cols), frame=[100, 100, cols * 50, rows * 20])]
        n = 2
        for c in range(cols):
            els.append(g(n, "AXColumn", title=chr(65 + c), parent=1, frame=[100 + c * 50, 100, 50, rows * 20])); n += 1
        for r in range(rows):
            for c in range(cols):
                els.append(g(n, "AXCell", title=data.get((r, c), ""), parent=1,
                              frame=[100 + c * 50, 100 + r * 20, 50, 20], actions=("AXPress",))); n += 1
        for r in range(rows):
            els.append(g(n, "AXMenuButton", title="Row %d reference tab" % (r + 1), frame=[80, 100 + r * 20, 20, 20])); n += 1
        return els

    def names(self, els):
        from pilot.observe import build_candidates
        return [c.label for c in build_candidates({"elements": els}, 120) if c.role == "AXCell"]

    def test_cells_are_named_by_column_letter_and_row(self):
        got = self.names(self.sheet(6, 3, {(0, 0): "Month", (0, 1): "Sales", (1, 0): "Jan", (1, 1): "120"}))
        self.assertIn("A1: Month", got)
        self.assertIn("B2: 120", got)
        self.assertIn("A3 (empty)", got)          # the row under the figures, where a total goes
        self.assertIn("C1 (empty)", got)          # the next free column
        self.assertNotIn("A6 (empty)", got)       # far from anything filled in
        self.assertNotIn("C6 (empty)", got)

    def test_a_blank_sheet_costs_two_lines(self):
        got = self.names(self.sheet(22, 7, {}))
        self.assertEqual(got, ["A1 (empty)", "A2 (empty)"])

    def test_the_column_and_row_holders_are_left_out(self):
        from pilot.observe import build_candidates
        roles = [c.role for c in build_candidates({"elements": self.sheet(4, 2, {(0, 0): "x"})}, 120)]
        self.assertNotIn("AXColumn", roles)

    def test_a_header_row_left_out_of_the_cells_still_counts(self):
        # Numbers, once its table has the keyboard: the header row's cells are gone, the columns still start at row 1
        els = [g(1, "AXTable", title="Table 1, 4 rows, 2 columns", frame=[100, 100, 100, 80]),
               g(2, "AXColumn", title="A", parent=1, frame=[100, 100, 50, 80]),
               g(3, "AXColumn", title="B", parent=1, frame=[150, 100, 50, 80])]
        n = 4
        for r, row in enumerate((("Pen, Row header cell", "4"), ("Row header cell", ""), ("Is Editing, Row header cell", ""))):
            for c, text in enumerate(row):
                els.append(g(n, "AXCell", title=text, parent=1, frame=[100 + c * 50, 120 + r * 20, 50, 20])); n += 1
        got = self.names(els)
        self.assertIn("A2: Pen", got)                      # not A1, and without the words about its kind
        self.assertIn("B2: 4", got)
        self.assertIn("A3 (empty)", got)                   # a header cell with nothing in it is empty
        self.assertIn("A4 (being edited: what you type goes here)", got)

    def test_a_table_said_twice_is_listed_once(self):
        from pilot.observe import build_candidates
        els = [g(1, "AXTable", title="Hardware", frame=[0, 0, 200, 60]),
               g(2, "AXColumn", parent=1, frame=[0, 0, 100, 60]),
               g(3, "AXCell", title="Desk", parent=2, frame=[0, 20, 100, 20]),
               g(4, "AXColumn", parent=1, frame=[100, 0, 100, 60]),
               g(5, "AXCell", title="$489.00", parent=4, frame=[100, 20, 100, 20]),
               g(6, "AXRow", parent=1, frame=[0, 20, 200, 20]),
               g(7, "AXCell", parent=6, frame=[0, 20, 100, 20]),
               g(8, "AXStaticText", value="Desk", parent=7, frame=[0, 20, 100, 20], actions=()),
               g(9, "AXCell", parent=6, frame=[100, 20, 100, 20]),
               g(10, "AXStaticText", value="$489.00", parent=9, frame=[100, 20, 100, 20], actions=())]
        cands = build_candidates({"elements": els}, 120)
        self.assertEqual([c.role for c in cands if c.role in ("AXRow", "AXCell", "AXColumn")], ["AXRow"])
        row = next(c for c in cands if c.role == "AXRow")
        self.assertIn("Desk", row.label)
        self.assertIn("$489.00", row.label)

    def test_what_a_table_says_is_kept_for_the_next_window(self):
        import collections
        from pilot.loop import _keep_text
        from pilot.observe import Observation, build_candidates
        def look(els, app, title):
            ob = Observation()
            ob.app, ob.window, ob.behind = {"name": app}, {"title": title}, None
            ob.candidates = build_candidates({"elements": els}, 120)
            return ob
        seen = collections.OrderedDict()
        page = [g(1, "AXTable", title="Hardware", frame=[0, 0, 200, 80])]
        n = 2
        for r, (name, price) in enumerate((("Standing desk", "$489.00"), ("Monitor arm", "$129.50"), ("Office chair", "$342.00"))):
            row = n
            page.append(g(row, "AXRow", parent=1, frame=[0, r * 20, 200, 20])); n += 1
            for k, text in enumerate((name, price)):
                page.append(g(n, "AXCell", parent=row, frame=[k * 100, r * 20, 100, 20])); n += 1
                page.append(g(n, "AXStaticText", value=text, parent=n - 1, frame=[k * 100, r * 20, 100, 20], actions=())); n += 1
        self.assertEqual(_keep_text(seen, look(page, "Safari", "Price list")), [])
        kept = _keep_text(seen, look(self.sheet(4, 2, {}), "Numbers", "Untitled"))
        self.assertEqual(len(kept), 1)
        self.assertIn("Office chair", kept[0][1])
        self.assertIn("$129.50", kept[0][1])
        self.assertNotIn("(empty)", kept[0][1])

    def test_a_cell_is_chosen_with_a_click_and_typed_into(self):
        from pilot.observe import Observation, build_candidates, find_named, Frame
        from pilot.actions import execute, ground, validate, parse_reply
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Numbers"}, {"title": "Untitled"}, None
        ob.candidates = build_candidates({"elements": self.sheet(4, 2, {(0, 0): "Month"})}, 120)
        ob.by_idx = {c.idx: c for c in ob.candidates}
        ob.frame = Frame(0, 0, 1000, 1000)

        class Client(object):
            def __init__(self): self.sent = []
            def call(self, method, params, timeout=None):
                self.sent.append((method, dict(params))); return {"ok": True}
        for line, want in (('press "A2 (empty)"', ["click"]),
                           ('type "A2 (empty)" "Jan\\t120\\nFeb\\t95"', ["click", "type"])):
            cl = Client()
            _, raws = parse_reply(line)
            raw = dict(raws[0])
            raw["target"] = find_named(ob, raw.pop("name"))[0].idx      # as the loop resolves a name
            a = validate(raw, ob)
            r = execute(a, ground(a, ob), cl, lambda: None, ob)
            self.assertTrue(r["ok"], line)
            self.assertEqual([m for m, _ in cl.sent], want, line)
            self.assertEqual((cl.sent[0][1]["x"], cl.sent[0][1]["y"]), (125.0, 130.0))    # the middle of A2
        self.assertEqual(cl.sent[1][1]["text"], "Jan\t120\nFeb\t95")

    def _ob(self, elements):
        from pilot.observe import Observation, build_candidates, Frame
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Numbers", "pid": 7}, {"title": "Untitled"}, None
        ob.candidates = build_candidates({"elements": elements}, 120, ob.extra)
        ob.by_idx = {c.idx: c for c in ob.candidates}
        ob.by_idx.update((c.idx, c) for c in ob.extra)
        ob.frame = Frame(0, 0, 1000, 1000)
        return ob

    def _run(self, ob, line, client):
        from pilot.observe import find_named
        from pilot.actions import execute, ground, validate, parse_reply
        raw = dict(parse_reply(line)[1][0])
        if "name" in raw:
            raw["target"] = find_named(ob, raw.pop("name"))[0].idx      # as the loop resolves a name
        a = validate(raw, ob)
        return execute(a, ground(a, ob), client, lambda: None, ob)

    def test_a_sidebar_of_buttons_does_not_push_a_tables_cells_off_the_list(self):
        # the helper lists a window level by level: a sidebar's buttons come before cells that sit
        # one level deeper, and a cut by count once left "A4" listed and "B4" unreachable
        from pilot.observe import find_named
        sheet = self.sheet(6, 3, {(0, 0): "Item", (0, 1): "Qty", (1, 0): "Ink", (1, 1): "7", (2, 0): "Tape"})
        cells = [e for e in sheet if e["role"] == "AXCell"]
        rest = [e for e in sheet if e["role"] != "AXCell"]
        side = [g(900 + i, "AXButton", title="Style %d" % i, frame=[800, 10 + 12 * i, 80, 10]) for i in range(200)]
        ob = self._ob(rest + side + cells)
        labels = [c.label for c in ob.candidates]
        for want in ("A3: Tape", "B3 (empty)", "C3 (empty)", "A4 (empty)", "B4 (empty)"):
            self.assertIn(want, labels)
        self.assertEqual(len([c for c in ob.candidates if not c.grid]), 120)          # the cut still holds for the rest
        self.assertEqual(sorted(ob.by_idx), list(range(1, len(ob.candidates) + len(ob.extra) + 1)))
        self.assertIn("B3 (empty)", ob.to_text([], False))

    def test_a_cell_is_found_by_its_place_however_the_rest_is_written(self):
        from pilot.observe import find_named
        ob = self._ob(self.sheet(22, 7, {(0, 0): "Month", (3, 1): "95"}))
        for name, want in (("B4 (empty)", "B4: 95"),            # filled since the planner last looked
                           ("A1: Mnth", "A1: Month"),            # changed since
                           ("b4", "B4: 95"), ("D9 (empty)", "D9 (empty)"), ("D9", "D9 (empty)")):
            c, _ = find_named(ob, name)
            self.assertIsNotNone(c, name)
            self.assertEqual(c.label, want, name)
        for name in ("ZZ9", "B4 or so", "Q4 results", "A1 Month"):
            self.assertIsNone(find_named(ob, name)[0], name)

    def test_typing_into_a_cell_already_open_for_editing_replaces_what_it_holds(self):
        sheet = self.sheet(4, 2, {(0, 0): "Month", (1, 0): "Dock, Is Editing"})
        ob = self._ob(sheet)
        cell = [c for c in ob.candidates if c.label.startswith("A2")][0]
        self.assertTrue(cell.editing)

        class Client(object):
            def __init__(self, keyboard): self.sent, self.keyboard = [], keyboard
            def call(self, method, params, timeout=None):
                self.sent.append(method + (":" + params["combo"] if method == "key" else ""))
                return dict(self.keyboard) if method == "keyboard" else {"ok": True}
        over = {"pid": 7, "role": "AXTextArea", "text": True, "frame": list(cell.frame)}
        elsewhere = {"pid": 7, "role": "AXTextArea", "text": True, "frame": [600, 600, 100, 20]}
        for kb, want in ((over, ["click", "keyboard", "key:cmd+a", "type"]),
                         (elsewhere, ["click", "keyboard", "type"]),                  # an editor over another cell
                         ({"pid": 7, "role": "AXTable", "text": False}, ["click", "keyboard", "type"])):
            cl = Client(kb)
            self.assertTrue(self._run(ob, 'type %d "Docking station"' % cell.idx, cl)["ok"])
            self.assertEqual(cl.sent, want)
        plain = [c for c in ob.candidates if c.label == "A3 (empty)"][0]
        cl = Client(over)
        self._run(ob, 'type %d "Webcam"' % plain.idx, cl)
        self.assertEqual(cl.sent, ["click", "type"])                                  # a cell not being edited: no question asked

    def test_the_keyboard_in_a_table_counts_as_somewhere_to_type(self):
        sheet = self.sheet(4, 2, {(0, 0): "Month"})
        self.assertFalse(self._ob(sheet).keyboard_in_table())
        [e for e in sheet if e["role"] == "AXTable"][0]["focused"] = True
        self.assertTrue(self._ob(sheet).keyboard_in_table())
        rows = [g(1, "AXOutline", frame=[0, 0, 500, 300]), g(2, "AXRow", parent=1, frame=[0, 0, 500, 20]),
                g(3, "AXCell", title="Reports", parent=2, frame=[0, 0, 200, 20])]
        rows[0]["focused"] = True
        self.assertFalse(self._ob(rows).keyboard_in_table())                          # a file list is not one

    def test_an_unlisted_empty_cell_is_still_reached_by_its_place(self):
        from pilot.observe import Observation, build_candidates, find_named
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Numbers"}, {"title": "Untitled"}, None
        ob.candidates = build_candidates({"elements": self.sheet(22, 7, {(0, 0): "Month"})}, 120, ob.extra)
        ob.by_idx = {c.idx: c for c in ob.candidates}
        ob.by_idx.update((c.idx, c) for c in ob.extra)
        self.assertNotIn("D9 (empty)", [c.label for c in ob.candidates])
        c, same = find_named(ob, "D9")
        self.assertIsNotNone(c)
        self.assertEqual((c.label, c.grid), ("D9 (empty)", True))
        self.assertIs(ob.by_idx[c.idx], c)
        self.assertEqual(len(set(ob.by_idx)), len(ob.candidates) + len(ob.extra))     # no number is used twice
        self.assertIsNone(find_named(ob, "ZZ9")[0])
        listed, _ = find_named(ob, "A1")
        self.assertEqual(listed.label, "A1: Month")
        text = ob.to_text([], False)
        self.assertIn("use any by its place", text)
        self.assertNotIn("D9 (empty)", text)

    def test_a_control_or_dialog_over_a_cell_takes_no_click_meant_for_the_cell(self):
        from pilot.loop import _covering
        from pilot.observe import Candidate
        cell = Candidate(0, g(1, "AXCell", title="4", frame=[0, 0, 50, 20]))
        self.assertIsNone(_covering(None))
        self.assertIsNone(_covering(cell))
        self.assertIsNone(_covering(Candidate(0, g(2, "AXTable", title="Table 1", frame=[0, 0, 500, 200]))))
        self.assertIsNone(_covering(Candidate(0, g(3, "AXStaticText", value="4", frame=[0, 0, 50, 20], actions=()))))
        self.assertIn("Delete", _covering(Candidate(0, g(4, "AXButton", title="Delete", frame=[0, 0, 50, 20]))))
        text_in_sheet = Candidate(0, g(5, "AXStaticText", value="Keep this document?", frame=[0, 0, 50, 20], actions=()))
        text_in_sheet.in_dialog = True
        self.assertIsNotNone(_covering(text_in_sheet))

    def test_a_press_that_did_nothing_is_only_repeated_by_hand_on_the_element_itself(self):
        from pilot.loop import _is_on_top
        from pilot.observe import Candidate
        btn = Candidate(1, g(1, "AXButton", title="Add", frame=[100, 100, 80, 24]))
        self.assertTrue(_is_on_top(btn, Candidate(0, g(1, "AXButton", title="Add", frame=[100, 100, 80, 24]))))
        self.assertTrue(_is_on_top(btn, Candidate(0, g(2, "AXStaticText", value="Add", frame=[120, 104, 40, 16], actions=()))))
        self.assertFalse(_is_on_top(btn, None))
        self.assertFalse(_is_on_top(btn, Candidate(0, g(3, "AXButton", title="Delete", frame=[110, 102, 30, 20]))))   # another control
        self.assertFalse(_is_on_top(btn, Candidate(0, g(4, "AXGroup", frame=[0, 0, 600, 400], actions=()))))        # something lying over it
        in_sheet = Candidate(0, g(5, "AXStaticText", value="Add", frame=[120, 104, 40, 16], actions=()))
        in_sheet.in_dialog = True
        self.assertFalse(_is_on_top(btn, in_sheet))

    def test_a_row_whose_other_columns_changed_is_still_that_row(self):
        from pilot.observe import Observation, build_candidates, match_candidate
        def look(date, extra=()):
            rows = [g(1, "AXOutline", frame=[0, 0, 600, 400])]
            for i, (name, d) in enumerate([("Images", date), ("holiday.jpg", "Today at 7:22 AM")] + list(extra)):
                rows.append(g(10 + i, "AXRow", title="%s | %s | --" % (name, d), parent=1, frame=[0, 20 * i, 600, 20]))
            ob = Observation()
            ob.app, ob.window, ob.behind = {"name": "Finder"}, {"title": "Downloads"}, None
            ob.candidates = build_candidates({"elements": rows}, 120)
            ob.by_idx = {c.idx: c for c in ob.candidates}
            return ob
        before, after = look("Today at 7:22 AM"), look("Today at 7:23 AM")
        folder = [c for c in before.candidates if c.role == "AXRow" and c.label.startswith("Images")][0]
        m = match_candidate(folder, after)
        self.assertIsNotNone(m)                                    # a file was dropped in: its date moved on
        self.assertTrue(m.label.startswith("Images | Today at 7:23"))
        two = look("Today at 7:23 AM", extra=[("Images", "Yesterday")])
        self.assertIsNone(match_candidate(folder, two))            # two rows of that name: neither is assumed

    def test_open_brings_a_running_app_forward_when_it_is_in_no_usual_folder(self):
        """Live: `open "Finder"` was looked for in /Applications and failed, five times out of five."""
        from pilot import actions as A
        from pilot.deskd_client import NotFound

        class Client(object):
            def __init__(self):
                self.sent = []

            def call(self, method, params, timeout=None):
                if method == "apps":
                    return [{"name": "Shelf", "pid": 7, "bundle_id": "test.shelf"}]
                self.sent.append((method, params))
                if method == "open":
                    raise NotFound("not_found", "no such file")
                return {"ok": True}

        def run(name):
            c = Client()
            a = A.Action("open")
            a.app = name
            A.execute(a, A.Grounded(None, None, None, "key"), c, lambda: None, None)
            return c.sent
        self.assertEqual(run("Shelf")[-1], ("activate", {"pid": 7}))
        for other in ("Shel", "/tmp/Shelf"):              # not that app: still not found
            with self.assertRaises(NotFound):
                run(other)

    def test_a_file_is_opened_by_name_from_a_folder_the_task_has_seen(self):
        import tempfile, os
        from pilot.loop import _file_named
        with tempfile.TemporaryDirectory() as d:
            d = os.path.realpath(d)
            os.makedirs(os.path.join(d, "Bench")); os.makedirs(os.path.join(d, "Other"))
            for rel in ("Bench/details.txt", "Bench/form.pdf", "Other/form.pdf", "Other/notes.txt"):
                open(os.path.join(d, rel), "w").close()
            places = {'Finder window "Bench"': os.path.join(d, "Bench"),
                      'TextEdit window "notes.txt"': os.path.join(d, "Other", "notes.txt")}
            self.assertEqual(_file_named(places, "details.txt"), os.path.join(d, "Bench", "details.txt"))
            self.assertEqual(_file_named(places, "notes.txt"), os.path.join(d, "Other", "notes.txt"))
            self.assertIsNone(_file_named(places, "form.pdf"))              # in two folders: not guessed
            for other in ("Numbers", "Numbers.app", "missing.txt", "/etc/hosts", "example.com/page", "", ".hidden.txt"):
                self.assertIsNone(_file_named(places, other), other)

    def test_rows_of_cells_in_a_list_are_unchanged(self):
        from pilot.observe import build_candidates
        els = [g(1, "AXTable", title="Files", frame=[0, 0, 400, 200]),
               g(2, "AXRow", parent=1, frame=[0, 0, 400, 20], actions=("AXPress",)),
               g(3, "AXCell", parent=2, frame=[0, 0, 200, 20]),
               g(4, "AXStaticText", value="report.pdf", parent=3, frame=[0, 0, 200, 20], actions=()),
               g(5, "AXCell", parent=2, frame=[200, 0, 200, 20]),
               g(6, "AXStaticText", value="12 KB", parent=5, frame=[200, 0, 200, 20], actions=())]
        cands = build_candidates({"elements": els}, 120)
        self.assertEqual([c.role for c in cands if c.role in ("AXRow", "AXCell")], ["AXRow"])
        self.assertIn("report.pdf", cands[[c.role for c in cands].index("AXRow")].label)

    def test_a_long_run_of_numbered_lookalikes_is_folded(self):
        from pilot.observe import Observation, build_candidates
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Numbers"}, {"title": "Untitled"}, None
        ob.candidates = build_candidates({"elements": self.sheet(22, 2, {(0, 0): "Month"})}, 120)
        text = ob.to_text([], False)
        self.assertIn('"Row 1 reference tab"', text)
        self.assertIn('"Row 22 reference tab"', text)
        self.assertNotIn('"Row 9 reference tab"', text)
        self.assertIn("continue the same way", text)
        self.assertIn('cell "A1: Month"', text)


class ReadingTheScreen(unittest.TestCase):
    """Text on the screen is there to be read: a sentence is shown whole,
    within a budget, and what a page says is kept when the window changes."""

    def look(self, els):
        from pilot.observe import Observation, build_candidates
        ob = Observation()
        ob.app, ob.window = {"name": "Preview", "bundle_id": "com.apple.Preview"}, {"title": "INV-1041.pdf"}
        ob.candidates = build_candidates({"elements": els}, 120)
        ob.behind = None
        return ob

    def test_a_sentence_of_static_text_is_shown_whole(self):
        line = "Invoice INV-1041   Date: 2026-10-02   Amount due: $1,250.00   Payable to Larkspur Holdings within 30 days"
        ob = self.look([el(1, "AXStaticText", value=line, actions=()), el(2, "AXButton", title="B" * 90)])
        text = ob.to_text([], False)
        self.assertIn("$1,250.00", text)
        self.assertIn("within 30 days", text)
        self.assertNotIn("B" * 60, text)                       # a button's name is still short

    def test_the_budget_for_one_look_holds(self):
        from pilot.observe import READING_BUDGET
        els = [el(i, "AXStaticText", value=("word%d " % i) * 60, actions=()) for i in range(1, 60)]
        text = self.look(els).to_text([], False)
        self.assertLess(len(text), READING_BUDGET + 60 * 110 + 1500)

    def test_what_a_page_says_is_kept_for_the_next_window(self):
        import collections
        from pilot.loop import _keep_text
        seen = collections.OrderedDict()
        page = self.look([el(i, "AXStaticText", value="Row %d: Widget %d costs $%d.00 and ships in two days" % (i, i, i * 10),
                             actions=()) for i in range(1, 8)])
        self.assertEqual(_keep_text(seen, page), [])
        sheet = self.look([el(1, "AXButton", title="Add")])
        sheet.app, sheet.window = {"name": "Numbers"}, {"title": "Untitled"}
        kept = _keep_text(seen, sheet)
        self.assertEqual(len(kept), 1)
        self.assertIn("Widget 7 costs $70.00", kept[0][1])
        # a secure field's contents never are
        secret = self.look([el(i, "AXStaticText", value="x" * 60, actions=(), secure=True) for i in range(1, 8)])
        secret.window = {"title": "Login"}
        _keep_text(seen, secret)
        self.assertNotIn("Preview: Login", seen)


class FilePanelFolder(unittest.TestCase):
    """A panel shows a folder's name, never its path. Two folders called Bench look alike in it."""

    @staticmethod
    def panel(rows, where="Bench", name="invoices", lister=True):
        from pilot.observe import Observation, build_candidates
        els = [g(1, "AXOutline", title="sidebar", frame=[0, 0, 150, 400])]
        for i, n in enumerate(("Documents", "Downloads | Arrow Down Circle", "Desktop")):
            els.append(g(10 + i, "AXRow", title=n, parent=1, frame=[0, 20 * i, 150, 20]))
        if lister:
            els.append(g(2, "AXOutline", title="list view", frame=[150, 0, 450, 300]))
            els.append(g(30, "AXRow", title="Name | Date Modified | go down | Size", parent=2, frame=[150, 0, 450, 20]))
            for i, n in enumerate(rows):
                els.append(g(40 + i, "AXRow", title="%s | Today at 11:18 AM | 211 bytes | CSV Document" % n, parent=2,
                             frame=[150, 20 + 20 * i, 450, 20]))
        els.append(g(60, "AXPopUpButton", title="Where:", value=where, frame=[200, 320, 150, 20]))
        els.append(g(61, "AXStaticText", value="Save As:", frame=[150, 350, 60, 20], actions=()))
        els.append(g(62, "AXTextField", value=name, frame=[220, 350, 200, 20]))
        els.append(g(63, "AXButton", title="Cancel", frame=[400, 380, 80, 20]))
        els.append(g(64, "AXButton", title="Export", frame=[500, 380, 80, 20]))
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Sheets"}, {"title": ""}, None
        ob.candidates = build_candidates({"elements": els}, 120)
        ob.by_idx = {c.idx: c for c in ob.candidates}
        return ob

    def test_a_panel_in_another_folder_of_the_same_name_is_caught_from_its_list(self):
        import tempfile, os
        from pilot import panels
        from pilot.places import file_panel
        with tempfile.TemporaryDirectory() as d:
            d = os.path.realpath(d)
            mine, old = os.path.join(d, "now", "Bench"), os.path.join(d, "before", "Bench")
            os.makedirs(mine); os.makedirs(old)
            for n in ("INV-1041.pdf", "INV-1042.pdf"):
                open(os.path.join(mine, n), "w").close()
            for n in ("hardware.csv", "Sales.numbers"):
                open(os.path.join(old, n), "w").close()
            places = {'Finder window "Bench"': mine}
            wrong = self.panel(["hardware", "Sales"])
            self.assertTrue(file_panel(wrong))
            self.assertEqual(panels.panel_where(wrong), "Bench")
            self.assertEqual(panels.panel_name(wrong), "invoices")
            self.assertEqual(panels.panel_rows(wrong), ["hardware", "Sales"])
            self.assertEqual(panels.mismatch(wrong, places), ("Bench", mine, "hardware"))
            # the right folder, listed with and without extensions: nothing to say
            self.assertIsNone(panels.mismatch(self.panel(["INV-1041.pdf", "INV-1042"]), places))
            # an empty list where the known folder has files
            self.assertEqual(panels.mismatch(self.panel([]), places), ("Bench", mine, ""))
            # a small panel with no list, another name, or two known folders of the name: it cannot be told
            self.assertIsNone(panels.mismatch(self.panel(["hardware"], lister=False), places))
            self.assertIsNone(panels.mismatch(self.panel(["hardware"], where="Documents"), places))
            self.assertIsNone(panels.mismatch(wrong, {"a": mine, "b": old}))
            # a folder this task has not used is named together with the ones it has; one it has used is not
            self.assertEqual(panels.elsewhere(self.panel([], where="Documents"), places), ("Documents", ["Bench"]))
            self.assertIsNone(panels.elsewhere(wrong, places))
            self.assertIsNone(panels.elsewhere(self.panel([], where="Documents"), {}))
            # where the file went, from the disk
            t0 = time.time()
            self.assertIsNone(panels.written([mine], "invoices", t0, wait_s=0.0))
            open(os.path.join(old, "invoices.csv"), "w").close()
            self.assertIsNone(panels.written([mine], "invoices", t0, wait_s=0.0))
            open(os.path.join(mine, "invoices.csv"), "w").close()
            self.assertEqual(panels.written([mine], "invoices", t0, wait_s=0.0), os.path.join(mine, "invoices.csv"))
            self.assertEqual(panels.written([mine], "invoices.csv", t0, wait_s=0.0), os.path.join(mine, "invoices.csv"))
            self.assertIsNone(panels.written([mine], "INV-1041", time.time() + 60, wait_s=0.0))   # there before, not written now


class SetNumber(unittest.TestCase):
    """Typing into a slider sets the number it holds, and never reports a value that is not there."""

    class C(object):
        idx, id, role = 6, "s1", "AXSlider"

        def __init__(self, frame=(100.0, 50.0, 200.0, 20.0)):
            self.frame = list(frame)

    def test_a_number_the_app_takes_is_set_through_accessibility(self):
        from pilot.actions import _set_number
        calls = []

        def send(m, p):
            calls.append((m, p))
            return {"applied": True, "value": 3.2, "min": 0, "max": 12}
        self.assertEqual(_set_number(send, self.C(), "3.2"), ({"ok": True}, "ax"))
        self.assertEqual(calls, [("ax_set_value", {"id": "s1", "value": 3.2})])     # a number, not its text

    def test_an_app_that_keeps_its_value_gets_the_knob_dragged_to_where_the_number_lies(self):
        from pilot.actions import _set_number
        state, calls = {"v": 0.0}, []

        def send(m, p):
            calls.append((m, p))
            if m == "drag":
                state["v"] = (p["to"][0] - 100.0) / 200.0 * 10
            return {"applied": False, "value": state["v"], "min": 0, "max": 10}
        self.assertEqual(_set_number(send, self.C(), "2,5"), ({"ok": True}, "drag"))
        drag = [p for m, p in calls if m == "drag"][0]
        self.assertEqual((drag["from"], drag["to"]), ([100.0, 60.0], [150.0, 60.0]))

    def test_a_control_that_does_not_move_is_never_reported_as_set(self):
        from pilot.actions import _set_number
        from pilot.deskd_client import BadRequest

        def send(m, p):
            return {"applied": False, "value": 1.0, "min": 0, "max": 10}
        with self.assertRaises(BadRequest) as e:
            _set_number(send, self.C(), "7")
        self.assertIn("holds 1 after its knob was dragged, not 7", str(e.exception))
        with self.assertRaises(BadRequest) as e:               # only the knob's own frame is known: nothing to drag along
            _set_number(send, self.C((68.0, 159.0, 12.0, 34.0)), "7")
        self.assertIn("did not take 7 (it holds 1)", str(e.exception))
        with self.assertRaises(BadRequest) as e:
            _set_number(send, self.C(), "loud")
        self.assertEqual(e.exception.code, "not_a_number")
