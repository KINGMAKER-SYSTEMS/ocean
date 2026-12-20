"""goto: the planner names a folder, the pilot finds it and writes the keys."""
import os
import shutil
import tempfile
import time
import unittest

from pilot.actions import InvalidAction, parse_reply
from pilot.places import PlaceIndex, file_panel, find_folder, recent_trail, resolve_place
from pilot.tests.helpers import Harness, chunks, last_user_text


class Cand(object):
    def __init__(self, role, label):
        self.role, self.label = role, label


class Ob(object):
    def __init__(self, *cands):
        self.candidates = [Cand(r, l) for r, l in cands]


class Lookup(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="places-test-")
        for rel in ("scratch/run-1/Bench", "scratch/run-2/Bench", "Documents/Reports/Q3", "Library/Bench",
                    "node_modules/Reports", ".hidden/Reports", "Documents/Launch.rtf-dir"):
            os.makedirs(os.path.join(self.root, rel))
        with open(os.path.join(self.root, "Documents", "Bench.txt"), "w") as f:
            f.write("a file, not a folder")
        old = time.time() - 3600
        os.utime(os.path.join(self.root, "scratch/run-1/Bench"), (old, old))

    def tearDown(self):
        shutil.rmtree(self.root, ignore_errors=True)

    def p(self, rel):
        return os.path.join(self.root, rel)

    def test_finds_a_folder_by_name_newest_first(self):
        self.assertEqual(find_folder("bench", [self.root]), [self.p("scratch/run-2/Bench"), self.p("scratch/run-1/Bench")])
        self.assertEqual(find_folder("the Bench folder", [self.root])[0], self.p("scratch/run-2/Bench"))
        self.assertEqual(find_folder("Q3", [self.root]), [self.p("Documents/Reports/Q3")])

    def test_stops_at_the_shallowest_level_and_skips_private_trees(self):
        # Reports exists under node_modules and a hidden folder too: neither is walked
        self.assertEqual(find_folder("Reports", [self.root]), [self.p("Documents/Reports")])
        self.assertEqual(find_folder("nothing-like-this", [self.root]), [])
        self.assertEqual(find_folder("a/b", [self.root]), [])
        self.assertEqual(find_folder("", [self.root]), [])

    def test_a_walk_keeps_to_its_time_budget(self):
        t0 = time.monotonic()
        find_folder("nothing-like-this", [self.root], budget_ms=0)
        self.assertLess(time.monotonic() - t0, 0.2)

    def test_a_window_seen_in_the_task_comes_before_the_disk(self):
        places = {'Finder window "Bench"': "/Users/sam/scratch/Bench", 'TextEdit window "Untitled"': ""}
        self.assertEqual(resolve_place("Bench", places, search=False), ("/Users/sam/scratch/Bench", "place", []))
        self.assertEqual(resolve_place("the bench folder", places, search=False)[0], "/Users/sam/scratch/Bench")
        # by the window's title when the folder's own name differs (a localised or renamed folder)
        self.assertEqual(resolve_place("Dokumente", {'Finder window "Dokumente"': "/Users/sam/Documents"}, search=False)[0],
                         "/Users/sam/Documents")
        # the place seen last wins, the others are reported
        two = {'Finder window "Bench"': "/a/Bench", 'folder "Bench"': "/b/Bench"}
        self.assertEqual(resolve_place("Bench", two, search=False), ("/b/Bench", "place", ["/a/Bench"]))

    def test_a_documents_window_is_not_a_folder(self):
        places = {'TextEdit window "Bench"': self.p("Documents/Bench.txt")}
        self.assertEqual(resolve_place("Bench", places, search=False), (None, "", []))

    def test_an_item_on_screen_then_the_disk(self):
        got = resolve_place("Q3", {}, on_screen=[self.p("Documents/Reports/Q3"), self.p("Documents/Bench.txt")], search=False)
        self.assertEqual(got, (self.p("Documents/Reports/Q3"), "screen", []))
        got = resolve_place("Bench", {}, roots=[self.root])
        self.assertEqual(got[:2], (self.p("scratch/run-2/Bench"), "disk"))      # the one changed last
        self.assertEqual(resolve_place("Bench", {}, search=False), (None, "", []))

    def test_a_folder_made_a_moment_ago_is_found_first_however_deep(self):
        deep = self.p("scratch/run-3/textedit-new-note-1/Bench")
        os.makedirs(deep)
        self.assertEqual([p for _, p in recent_trail("bench", [self.root], 200)], [deep])
        got = resolve_place("the bench folder", {}, roots=[self.root])
        self.assertEqual((got[0], got[1]), (deep, "disk"))

    def test_the_index_knows_this_machines_folders(self):
        ix = PlaceIndex([self.root])
        self.assertEqual(ix.lookup("Bench"), [])          # nothing until it has been read
        ix.build()
        self.assertGreaterEqual(ix.count, 8)
        self.assertEqual(ix.lookup("q3"), [self.p("Documents/Reports/Q3")])
        self.assertEqual(ix.lookup("Reports"), [self.p("Documents/Reports")])     # not the one under node_modules
        self.assertEqual(set(ix.lookup("bench")), {self.p("scratch/run-1/Bench"), self.p("scratch/run-2/Bench")})
        # with the index read a moment ago, a miss costs no walk and a folder made since is still found
        t0 = time.monotonic()
        self.assertEqual(resolve_place("nothing-like-this", {}, roots=[self.root], index=ix), (None, "", []))
        self.assertLess(time.monotonic() - t0, 0.15)
        new = self.p("Documents/Fresh")
        os.makedirs(new)
        self.assertEqual(resolve_place("Fresh", {}, roots=[self.root], index=ix)[0], new)
        # a folder deleted since the read is not offered
        shutil.rmtree(self.p("Documents/Reports/Q3"))
        self.assertEqual(ix.lookup("q3"), [])

    def test_a_path_given_outright_must_exist(self):
        self.assertEqual(resolve_place(self.p("Documents/Reports"), {}), (self.p("Documents/Reports"), "path", []))
        self.assertEqual(resolve_place("/Users/sam/Users/sam/made/up", {}), (None, "", []))
        self.assertEqual(resolve_place(self.p("Documents/Bench.txt"), {}), (None, "", []))


class Panel(unittest.TestCase):
    def test_a_save_or_open_panel_and_nothing_else(self):
        save = Ob(("AXTextField", "Save As:"), ("AXButton", "Cancel"), ("AXButton", "Save"))
        opens = Ob(("AXOutline", ""), ("AXButton", "Cancel"), ("AXButton", "Open"))
        alert = Ob(("AXStaticText", "Do you want to save the changes?"), ("AXButton", "Cancel"), ("AXButton", "Save"),
                   ("AXButton", "Don't Save"))
        doc = Ob(("AXTextArea", "body"), ("AXButton", "Save"))
        self.assertTrue(file_panel(save))
        self.assertTrue(file_panel(opens))
        self.assertFalse(file_panel(alert))
        self.assertFalse(file_panel(doc))
        self.assertFalse(file_panel(None))


class Commands(unittest.TestCase):
    def test_goto_takes_a_name(self):
        self.assertEqual(parse_reply('goto "Bench"')[1], [{"do": "goto", "place": "Bench"}])
        self.assertEqual(parse_reply("goto Bench")[1], [{"do": "goto", "place": "Bench"}])
        self.assertEqual(parse_reply('key cmd+s ; type "Launch update" ; goto "Bench" ; key return')[1][2],
                         {"do": "goto", "place": "Bench"})
        with self.assertRaises(InvalidAction):
            parse_reply("goto")

    def test_a_whole_task_fits_one_reply(self):
        line = 'key cmd+n ; type "Hi" ; key cmd+s ; type "Launch update" ; goto "Bench" ; key return'
        self.assertEqual([a["do"] for a in parse_reply(line)[1]], ["key", "type", "key", "type", "goto", "key"])
        with self.assertRaises(InvalidAction):
            parse_reply(" ; ".join(["key down"] * 60))      # that long is not a command line at all

    def test_a_point_written_with_a_comma(self):
        want = [{"do": "click", "target": {"x": 467, "y": 520}}]
        for line in ("click 467,520", "click 467, 520", "click (467,520)", "click (467, 520)", "click 467 520"):
            self.assertEqual(parse_reply(line)[1], want, line)

    def test_press_return_as_a_sentence_is_not_a_key(self):
        for line in ("Press Return", "Press Enter", "press return"):
            with self.assertRaises(InvalidAction):
                parse_reply(line)
        self.assertEqual(parse_reply("press cmd+shift+g")[1], [{"do": "key", "combo": "cmd+shift+g"}])
        self.assertEqual(parse_reply("key return")[1], [{"do": "key", "combo": "return"}])


class Loop(unittest.TestCase):
    def setUp(self):
        self.h = None
        self.root = tempfile.mkdtemp(prefix="places-loop-")

    def tearDown(self):
        if self.h:
            self.h.close()
        shutil.rmtree(self.root, ignore_errors=True)

    def _run(self, lines, goal, **cfg):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(lines[min(n, len(lines)) - 1])
        self.h = h = Harness(rule, **cfg)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say(goal)
        return h, r, h.wait_done(r["task_id"], timeout=15)

    def test_the_note_task_in_one_reply(self):
        """Type a note and save it in a folder another window shows: one
        model call does it, and the path typed is the real one, not the model's."""
        h, r, done = self._run(['type "Ship Friday." ; key cmd+s ; type "Launch update" ; goto "Harbor" ; key return',
                                'done "Saved Launch update in Harbor."'],
                               "write a note that says Ship Friday and save it as Launch update in the Harbor folder")
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertEqual(w["editor_text"], "Ship Friday.")
        self.assertEqual(w["saved_to"], "/Volumes/Demo/Harbor/Launch update")
        self.assertIsNone(w["panel"])
        self.assertEqual(len(h.model.requests), 2)
        self.assertEqual([e for e in h.events if e["event"] == "review"], [])
        typed = [x["params"]["text"] for x in h.input_log() if x["method"] == "type" and x["status"] == "ok"]
        self.assertEqual(typed, ["Ship Friday.", "Launch update", "/Volumes/Demo/Harbor"])
        j = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "goto"]
        self.assertEqual((j[0]["found"], j[0]["source"], j[0]["where"]), (True, "place", "panel"))
        # the next look tells the planner where it went
        self.assertIn('goto "Harbor" = /Volumes/Demo/Harbor', last_user_text(h.model.requests[1]["body"]))

    def test_no_panel_after_save_means_stop_not_finder(self):
        """cmd+s on a document that already has a name opens no panel. The
        folder jump that follows must not open Finder and press Return there."""
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['key cmd+s ; goto "Harbor" ; key return', 'done "Already saved."'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text",
                               "saved_to": "/Volumes/Demo/Harbor/Launch update"})
        r = h.pilot.say("save this in the Harbor folder")
        done = h.wait_done(r["task_id"], timeout=15)
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertEqual(w["front"], "Editor")
        self.assertEqual(w.get("opened") or [], [])
        keys = [x["params"]["combo"] for x in h.input_log() if x["method"] == "key" and x["status"] == "ok"]
        self.assertEqual(keys, ["cmd+s"])                       # the Return after the jump never ran
        j = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "goto"]
        self.assertEqual(j[0]["where"], "no_panel")
        self.assertIn("No Save or Open panel is open", last_user_text(h.model.requests[1]["body"]))

    def test_a_folder_found_on_disk(self):
        os.makedirs(os.path.join(self.root, "work", "Bench"))
        h, r, done = self._run(['key cmd+s ; goto "Bench" ; key return', 'done "ok"'], "save this in the Bench folder",
                               place_search=True, place_roots=[self.root])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["saved_to"], os.path.join(self.root, "work", "Bench", "Untitled"))
        j = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "goto"]
        self.assertEqual(j[0]["source"], "disk")

    def test_the_planner_opened_the_field_itself(self):
        h, r, done = self._run(["key cmd+s", "key cmd+shift+g", 'goto "Harbor"', "key return", 'done "ok"'], "save it in Harbor")
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["saved_to"], "/Volumes/Demo/Harbor/Untitled")
        combos = [x["params"].get("combo") for x in h.input_log() if x["method"] == "key" and x["status"] == "ok"]
        self.assertEqual(combos.count("cmd+shift+g"), 1)

    def test_outside_a_panel_the_folder_is_opened(self):
        h, r, done = self._run(['goto "Harbor"', 'done "ok"'], "show me the Harbor folder")
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertEqual(w["opened"], ["/Volumes/Demo/Harbor"])
        self.assertEqual(w["front"], "Files")
        self.assertEqual([x for x in h.input_log() if x["method"] == "type"], [])

    def test_no_such_folder_is_said_once_then_asked(self):
        def rule(body, idx, srv):
            return chunks('goto "Nowhere"')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        h.pilot.say("save it in the Nowhere folder")
        h.wait_event(lambda e: e["event"] == "caption" and "Where is it?" in str(e.get("text")), timeout=15)
        self.assertIn("No folder called", last_user_text(h.model.requests[1]["body"]))
        self.assertEqual([x for x in h.input_log() if x["method"] in ("type", "key", "open")], [])
        self.assertEqual(len(h.model.requests), 2)

    def test_a_made_up_path_is_never_typed(self):
        h, r, done = self._run(['key cmd+s ; goto "/Users/sam/Users/sam/scratch/made-up/Bench"', 'done "could not find it"'],
                               "save it in the Bench folder")
        typed = [x["params"]["text"] for x in h.input_log() if x["method"] == "type"]
        self.assertEqual(typed, [])
        self.assertIn("No folder called", last_user_text(h.model.requests[1]["body"]))
        self.assertIsNone(h.world()["saved_to"])


if __name__ == "__main__":
    unittest.main()
