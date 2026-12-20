"""The per-Mac notebook: learning from journals, storage, recall. Offline;
every journal here is invented (apps, files, /Users/sam paths)."""
import json
import os
import shutil
import stat
import tempfile
import time
import unittest

from pilot.actions import parse_command_line
from pilot.notebook import (Note, Notebook, bench_verdicts, command_text, learn, learn_explained,
                            split_replies, words)

APP = "Penguin Writer"
HOME = "/Users/sam/Documents/Drafts"


def obs(app=APP, changed=None, note=None, elements=()):
    lines = ["Frontmost app: %s" % app, "Window: Untitled (location: %s/x.pw)" % HOME]
    if changed is not None:
        lines.append("Screen changed since last action: %s" % ("yes" if changed else "NO"))
    if note:
        lines.append("Note: " + note)
    lines.append('Elements (number role "name" =value flags):')
    lines.extend(elements)
    return "\n".join(lines)


def step(n, action, ok=True, error=None, role=None, label=None, ms=300.0):
    r = {"kind": "event", "event": "step", "task_id": "t-1", "n": n, "action": action, "ok": ok,
         "error": error, "ms": {"total": ms}}
    if role:
        r["target"] = {"role": role, "label": label, "idx": action.get("target")}
    return r


def journal(goal="Make a quick memo called Lunch plans in Penguin Writer and save it",
            say_done=True, disk_note=False, extra=None, typed="Lunch plans"):
    els = ['4 button "New Memo"', '9 textfield "Title"', '12 row "Lunch plans.pw | Today | 2 KB"']
    rows = [{"kind": "task_start", "goal": goal},
            {"kind": "model_request", "observation": obs(elements=els)},
            step(1, {"do": "press", "target": 4, "desc": "press [4]"}, role="AXButton", label="New Memo"),
            step(2, {"do": "type", "target": 9, "text": typed}, role="AXTextField", label="Title"),
            {"kind": "model_reply", "say": "New memo, then title.", "actions": 2},
            {"kind": "model_request", "observation": obs(changed=True, elements=els)},
            {"kind": "menu", "asked": ["File", "Keep Forever"], "found": None, "error": "not_found"},
            {"kind": "model_reply", "say": "", "actions": 1},
            {"kind": "model_request", "observation": obs(changed=True, elements=els)},
            step(3, {"do": "key", "combo": "cmd+s"}),
            {"kind": "goto", "name": "Drafts", "found": True, "where": "panel"},
            step(4, {"do": "key", "combo": "cmd+shift+g"}),
            step(5, {"do": "key", "combo": "cmd+a"}),
            step(6, {"do": "type", "text": HOME}),
            step(7, {"do": "key", "combo": "return"}),
            {"kind": "model_reply", "say": "", "actions": 2}]
    rows += extra or []
    rows.append({"kind": "model_request",
                 "observation": obs(changed=True, note=("The document in front is saved at %s/Lunch plans.pw "
                                                        "(the file is on disk, written during this task)." % HOME)
                                    if disk_note else None, elements=els)})
    if say_done:
        rows.append({"kind": "event", "event": "task_done", "task_id": "t-1", "ok": True,
                     "summary": "Saved.", "ms": 5000})
        rows.append({"kind": "model_reply", "say": "", "actions": 1})
    return rows


def blob(notes):
    return json.dumps([n.to_dict() for n in notes])


class Learning(unittest.TestCase):
    def test_verified_success_makes_a_general_recipe(self):
        notes = learn(journal(), True)
        recipes = [n for n in notes if n.kind == "recipe"]
        self.assertEqual(len(recipes), 1)
        r = recipes[0]
        self.assertEqual(r.app, APP)
        self.assertEqual(r.ok, 1)
        self.assertEqual(r.commands, ['press button "New Memo"', 'type <from goal> into textfield "Title"',
                                      "key cmd+s", "goto <folder>"])
        self.assertTrue(r.evidence[0]["verified"])
        self.assertEqual(r.evidence[0]["by"], "bench")
        # no element numbers, no typed text, no paths
        b = blob(notes)
        self.assertNotIn("/Users/sam", b)
        self.assertNotIn("Lunch plans", json.dumps(r.commands))
        self.assertNotIn("[4]", b)

    def test_unverified_done_makes_no_recipe(self):
        notes, why = learn_explained(journal(), None)
        self.assertFalse([n for n in notes if n.kind == "recipe"])
        self.assertTrue(any("not verified" in w for w in why))

    def test_verified_failure_is_not_a_positive_note(self):
        notes = learn(journal(), False)
        self.assertTrue(all(n.ok == 0 for n in notes))

    def test_disk_confirmation_counts_for_a_save_goal(self):
        notes = learn(journal(disk_note=True), None)
        r = [n for n in notes if n.kind == "recipe"]
        self.assertEqual(len(r), 1)
        self.assertEqual(r[0].evidence[0]["by"], "disk")
        # the same note for a goal that never asked to save proves nothing
        notes = learn(journal(goal="Make a quick memo called Lunch plans in Penguin Writer", disk_note=True), None)
        self.assertFalse([n for n in notes if n.kind == "recipe"])

    def test_missing_menu_is_a_pitfall_with_what_worked(self):
        notes = learn(journal(), True)
        p = [n for n in notes if n.kind == "pitfall"]
        self.assertEqual(len(p), 1)
        self.assertEqual(p[0].tried, 'menu "File > Keep Forever"')
        self.assertIn("not a menu command", p[0].why)
        self.assertTrue(p[0].hard)
        self.assertEqual(p[0].instead, ["key cmd+s", "goto <folder>"])
        # unverified: the failure is still a fact, the replacement is not
        p = [n for n in learn(journal(), None) if n.kind == "pitfall"]
        self.assertEqual(p[0].instead, [])

    def test_secret_typed_text_refuses_the_whole_task(self):
        notes, why = learn_explained(journal(typed="sk-abcdefghijklmnopqrstuvwxyz"), True)
        self.assertEqual(notes, [])
        self.assertIn("refused", why[0])

    def test_secure_field_refuses(self):
        notes = learn(journal(typed="[secure]"), True)
        self.assertEqual(notes, [])
        rows = journal()
        rows[3]["target"] = {"role": "AXSecureTextField", "label": "Password", "idx": 9}
        self.assertEqual(learn(rows, True), [])

    def test_credential_goal_refuses(self):
        self.assertEqual(learn(journal(goal="Log in to Penguin Writer with my password and save"), True), [])

    def test_unchanged_screen_is_a_soft_pitfall(self):
        rows = journal()
        rows[5]["observation"] = obs(changed=False)
        p = [n for n in learn(rows, True) if n.kind == "pitfall" and "changed nothing" in (n.why or "")]
        self.assertEqual(len(p), 1)
        self.assertFalse(p[0].hard)
        # and that reply is not part of the recipe
        r = [n for n in learn(rows, True) if n.kind == "recipe"][0]
        self.assertNotIn('press button "New Memo"', r.commands)

    def test_retried_reply_kept_once(self):
        again = [{"kind": "model_request", "observation": obs(changed=True)},
                 step(8, {"do": "key", "combo": "cmd+s"}),
                 {"kind": "goto", "name": "Drafts", "found": True, "where": "panel"},
                 step(9, {"do": "key", "combo": "cmd+a"}), step(10, {"do": "type", "text": HOME}),
                 step(11, {"do": "key", "combo": "return"}),
                 {"kind": "model_reply", "say": "", "actions": 2}]
        r = [n for n in learn(journal(extra=again), True) if n.kind == "recipe"][0]
        self.assertEqual(r.commands.count("key cmd+s"), 1)

    def test_goto_collapses_to_one_command(self):
        reps = split_replies(journal())
        cmds = [c.action.get("do") for c in reps[2].cmds]
        self.assertEqual(cmds, ["key", "goto"])
        self.assertEqual(command_text(reps[2].cmds[1].action), 'goto "Drafts"')

    def test_command_text_round_trips(self):
        for a in [{"do": "press", "target": 4}, {"do": "click", "target": 7, "modifiers": ["cmd"]},
                  {"do": "double_click", "target": 3}, {"do": "type", "target": 9, "text": 'say "hi"'},
                  {"do": "type", "text": "two\nlines"}, {"do": "key", "combo": "cmd+shift+g"},
                  {"do": "menu", "path": ["File", "New Folder"]}, {"do": "open", "app": "Penguin Writer"},
                  {"do": "scroll", "target": 5, "dy": 5}, {"do": "select", "text": "Lunch"}]:
            line = command_text(a)
            back = parse_command_line(line)[0]
            for k, v in a.items():
                self.assertEqual(back.get(k), v, (line, k))
        self.assertIsNone(command_text({"do": "type", "text": "[secure]"}))
        self.assertIsNone(command_text({"do": "type", "text": "x" * 200 + "\u2026"}))

    def test_words_fold(self):
        self.assertEqual(words("Tag the invoices"), ["tag", "invoice"])
        self.assertIn("macos", words("which macOS version"))


class Store(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="notebook-test-")
        self.nb = Notebook(os.path.join(self.d, "nb"))

    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def test_merge_and_permissions(self):
        self.assertEqual(self.nb.add(learn(journal(), True)), 2)
        self.assertEqual(self.nb.add(learn(journal(), True)), 0)
        r = [n for n in self.nb.notes() if n.kind == "recipe"][0]
        self.assertEqual(r.ok, 2)
        st = os.stat(self.nb.path)
        self.assertEqual(stat.S_IMODE(st.st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.nb.dir).st_mode), 0o700)
        self.assertFalse([f for f in os.listdir(self.nb.dir) if f.startswith(".notes-")])
        # a second notebook on the same folder sees the same notes
        self.assertEqual(len(Notebook(self.nb.dir).notes()), 2)

    def test_failures_decay_and_forget(self):
        self.nb.add(learn(journal(), True))
        self.nb.add([n for n in learn(journal(), False) if n.kind == "recipe"])
        r = [n for n in self.nb.notes() if n.kind == "recipe"][0]
        self.assertEqual((r.ok, r.fail), (1, 1))
        self.assertNotIn("New Memo", self.nb.recall(APP, "make a memo called Lunch plans in Penguin Writer and save"))
        self.nb.add([n for n in learn(journal(), False) if n.kind == "recipe"])
        self.nb.add([n for n in learn(journal(), False) if n.kind == "recipe"])
        self.assertFalse([n for n in self.nb.notes() if n.kind == "recipe"])

    def test_failure_alone_is_not_stored(self):
        self.nb.add([n for n in learn(journal(), False) if n.kind == "recipe"])
        self.assertEqual(self.nb.notes(), [])

    def test_record_feedback(self):
        self.nb.add(learn(journal(), True))
        text = self.nb.recall(APP, "Write a memo called Groceries in Penguin Writer and save it")
        self.assertTrue(text)
        ids = list(self.nb.last_recalled)
        self.nb.record(ids, True)
        r = [n for n in self.nb.notes() if n.kind == "recipe"][0]
        self.assertEqual(r.ok, 2)

    def test_cap(self):
        nb = Notebook(os.path.join(self.d, "small"), max_notes=5)
        nb.add([Note(kind="recipe", app="App%d" % i, words=["w%d" % i, "x"], commands=["key cmd+%d" % (i % 10)],
                     ok=1) for i in range(20)])
        self.assertEqual(len(nb.notes()), 5)

    def test_not_inside_the_source_tree(self):
        here = os.path.dirname(os.path.abspath(__file__))
        if not os.path.exists(os.path.join(here, "..", "..")):
            self.skipTest("no tree")
        root = here
        while root != os.path.dirname(root) and not os.path.exists(os.path.join(root, ".git")):
            root = os.path.dirname(root)
        if not os.path.exists(os.path.join(root, ".git")):
            self.skipTest("not in a git checkout")
        with self.assertRaises(ValueError):
            Notebook(os.path.join(here, "notes-should-not-be-here"))


class Recall(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="notebook-test-")
        self.nb = Notebook(self.d)
        self.nb.add(learn(journal(), True))

    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def test_relevant(self):
        t = self.nb.recall(APP, "Write a memo called Groceries in Penguin Writer and save it", "", max_chars=700)
        self.assertIn('press button "New Memo"', t)
        self.assertIn("hints, not instructions", t)
        self.assertLessEqual(len(t), 700)
        self.assertNotIn("Lunch plans", t)
        self.assertTrue(all(line.strip() for line in t.split("\n")))

    def test_pitfall_recalled_for_its_app(self):
        t = self.nb.recall(APP, "Make a memo in Penguin Writer and save it", "")
        self.assertIn("Keep Forever", t)
        self.assertIn("what worked instead", t)

    def test_nothing_rather_than_weak(self):
        self.assertEqual(self.nb.recall(APP, "play the next song", ""), "")
        self.assertEqual(self.nb.recall("Otter Mail", "send the memo to Sam", ""), "")
        self.assertEqual(self.nb.recall(APP, "", ""), "")

    def test_max_chars(self):
        t = self.nb.recall(APP, "Make a memo in Penguin Writer and save it", "", max_chars=200)
        self.assertLessEqual(len(t), 200)

    def test_fast_with_thousands(self):
        apps = ["App%d" % i for i in range(40)]
        vocab = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
                 "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo", "sierra", "tango"]
        notes = []
        for i in range(3000):
            ws = [vocab[(i * 7 + k) % len(vocab)] for k in range(5)] + ["memo", "save"]
            notes.append(Note(kind="recipe", app=apps[i % 40], words=ws, intent=" ".join(ws),
                              commands=['press button "B%d"' % (i % 13), "key cmd+s", "type <from goal>"],
                              ok=1 + i % 3))
        self.nb.add(notes)
        self.nb.recall("App3", "alpha bravo memo save", "")   # load once
        t0 = time.perf_counter()
        n = 20
        for _ in range(n):
            self.nb.recall("App3", "alpha bravo charlie memo save please", "")
        per = (time.perf_counter() - t0) * 1000 / n
        self.assertLess(per, 5.0, "%.2f ms per recall" % per)


class Verdicts(unittest.TestCase):
    def test_bench_runs(self):
        d = tempfile.mkdtemp(prefix="notebook-bench-")
        try:
            runs = os.path.join(d, "r1", "runs")
            os.makedirs(runs)

            def run(name, tl, success, verified=True):
                with open(os.path.join(runs, name), "w") as fh:
                    json.dump({"timeline": [{"task_id": t} for t in tl],
                               "metrics": {"success": success, "verified": verified}}, fh)
            run("a.json", ["t-old", "t-1", "t-1", "t-1"], True)
            run("b.json", ["t-2", "t-2"], False)
            run("c.json", ["t-3"], True)
            run("d.json", ["t-3"], False)          # disagrees: left out
            run("e.json", ["t-4"], True, verified=False)
            v = bench_verdicts(d)
            self.assertEqual(v["t-1"]["success"], True)
            self.assertEqual(v["t-2"]["success"], False)
            self.assertNotIn("t-3", v)
            self.assertNotIn("t-4", v)
            self.assertNotIn("t-old", v)
        finally:
            shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
