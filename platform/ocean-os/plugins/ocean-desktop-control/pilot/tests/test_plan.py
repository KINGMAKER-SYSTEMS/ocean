"""A goal of several parts is thought through once, before the first step; an empty `done` is
not a report; Finder's search is answered from the disk; a declined step sent again gets one
more reply."""
import os
import shutil
import tempfile
import time
import unittest

from pilot import loop, prompts
from pilot.loop import Task
from pilot.observe import Candidate, Observation
from pilot.tests.helpers import Harness, chunks, goal_text, last_user_text

LONG = ("gather the three quarterly notes into one new document, put a heading over each one, "
        "and save the result as Summary in the reports folder")
PLAN = ("Already there: an Editor window with a document in it.\n\nPlan:\n1. Editor: key cmd+a to select the text.\n"
        "2. Editor: `menu \"Format > Font > Bold\"` to make it bold.\n3. Editor: key cmd+s.\n\n"
        "Done when: the document is saved under the name Summary.")


class PlanFirst(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, say=LONG, **cfg):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1])
        self.h = h = Harness(rule, **cfg)
        h.fake("_fake.front", {"app": "Editor"})
        r = h.pilot.say(say)
        return h, h.wait_done(r["task_id"], timeout=20)

    def test_a_long_goal_is_planned_once_and_the_plan_stays_with_the_goal(self):
        h, done = self._run([PLAN, "key cmd+a ; key cmd+c", 'done "ok"'], plan_first=True)
        self.assertTrue(done["ok"], done)
        first, second, third = (r["body"] for r in h.model.requests[:3])
        self.assertIn(prompts.PLAN_ASK, last_user_text(first))           # asked for with the first look in hand
        self.assertEqual(first.get("reasoning_effort"), "low")           # and with time to think
        self.assertNotIn(prompts.PLAN, goal_text(first))
        for body in (second, third):
            g = goal_text(body)
            self.assertIn(prompts.PLAN, g)
            self.assertIn("  1. Editor: key cmd+a to select the text.", g)
            self.assertIn('  2. Editor: menu "Format > Font > Bold" to make it bold.', g)   # no code marks
            self.assertIn("  Done when: the document is saved under the name Summary.", g)
            self.assertNotIn(prompts.PLAN_ASK, last_user_text(body))
        self.assertEqual(len(h.model.requests), 3)                       # one planning call, not one per look
        log = h.fake("_fake.log")
        log = log.get("log", log) if isinstance(log, dict) else log
        self.assertEqual([e["params"].get("combo") for e in log if e.get("method") == "key"], ["cmd+a", "cmd+c"])

    def test_a_done_after_one_step_of_a_three_step_plan_is_checked_against_the_goal(self):
        h, done = self._run([PLAN, "key cmd+a", 'done "ok"', 'done "all three steps are shown finished"'], plan_first=True)
        self.assertEqual(len(h.model.requests), 4)                       # the early done did not end the task
        self.assertIn(prompts.DONE_CHECK, last_user_text(h.model.requests[3]["body"]))
        self.assertEqual(done["summary"], "all three steps are shown finished")

    def test_a_plan_that_is_being_written_at_the_deadline_is_let_finish(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(PLAN, size=40, delay=0.12) if n == 1 else chunks(["key cmd+a", 'done "ok"'][min(n, 3) - 2])
        self.h = h = Harness(rule, plan_first=True, plan_wait_s=30.0, plan_timeout_s=0.3, plan_grace_s=6.0)
        h.fake("_fake.front", {"app": "Editor"})
        done = h.wait_done(h.pilot.say(LONG)["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertIn("  1. Editor: key cmd+a to select the text.", goal_text(h.model.requests[1]["body"]))
        plan = [x for x in h.pilot.journal.history(done["task_id"]) if x.get("kind") == "plan"][0]
        self.assertTrue(plan["ok"] and plan["ms"] > 300, plan)

    def test_a_plan_that_has_not_begun_by_the_deadline_is_dropped(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(PLAN, size=4000, delay=1.5) if n == 1 else chunks(["key cmd+a", 'done "ok"'][min(n, 3) - 2])
        self.h = h = Harness(rule, plan_first=True, plan_wait_s=30.0, plan_timeout_s=0.3, plan_grace_s=6.0)
        h.fake("_fake.front", {"app": "Editor"})
        done = h.wait_done(h.pilot.say(LONG)["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertNotIn(prompts.PLAN, goal_text(h.model.requests[1]["body"]))
        plan = [x for x in h.pilot.journal.history(done["task_id"]) if x.get("kind") == "plan"][0]
        self.assertTrue(not plan["ok"] and plan["ms"] < 1400, plan)

    def _slow_plan(self, replies, plan_s=1.2, **cfg):
        def rule(body, idx, srv):
            if prompts.PLAN_ASK in last_user_text(body):
                return chunks(PLAN, size=4000, delay=plan_s)
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1], delay=0.02)
        self.h = h = Harness(rule, plan_first=True, plan_wait_s=0.2, **cfg)
        h.fake("_fake.front", {"app": "Editor"})
        return h

    def test_a_slow_plan_does_not_hold_up_the_first_step_and_joins_when_it_lands(self):
        h = self._slow_plan(["key cmd+a", "wait 1500", "key cmd+c", 'done "ok"', 'done "it is all there"'])
        done = h.wait_done(h.pilot.say(LONG)["task_id"], timeout=20)
        rest = [r["body"] for r in h.model.requests if prompts.PLAN_ASK not in last_user_text(r["body"])]
        self.assertEqual(len(h.model.requests) - len(rest), 1)
        self.assertNotIn(prompts.PLAN, goal_text(rest[0]))               # the first step went ahead
        self.assertIn("  1. Editor: key cmd+a to select the text.", goal_text(rest[2]))
        plan = [x for x in h.pilot.journal.history(done["task_id"]) if x.get("kind") == "plan"][0]
        self.assertTrue(plan["ok"] and plan["after_steps"] >= 1 and not plan["stale"], plan)

    def test_a_plan_for_a_request_that_has_changed_or_ended_is_dropped(self):
        h = self._slow_plan(["key cmd+a", 'done "ok"', 'done "really ok"'], plan_s=1.0)
        done = h.wait_done(h.pilot.say(LONG)["task_id"], timeout=20)
        time.sleep(1.3)
        self.assertIsNone(h.pilot._plan_call)
        self.assertEqual([e for e in h.events if e["event"] == "outline"], [])
        task = h.pilot._last_task
        task.plan_ready, task.plan_said = {"lines": ["  1. a", "  2. b"], "ms": 1, "error": None, "text": ""}, 0
        task.corrections.append("no, the other one")
        task.outline = None
        h.pilot._take_plan(task)
        self.assertIsNone(task.outline)

    def test_a_short_goal_acts_at_once(self):
        h, done = self._run(["key cmd+a", 'done "ok"'], say="select everything here", plan_first=True)
        self.assertTrue(done["ok"], done)
        self.assertNotIn(prompts.PLAN_ASK, last_user_text(h.model.requests[0]["body"]))
        self.assertEqual(len(h.model.requests), 2)

    def test_no_plan_worth_the_name_and_the_task_goes_on_without_one(self):
        h, done = self._run(["Sure.", "key cmd+a", 'done "ok"'], plan_first=True)
        self.assertTrue(done["ok"], done)
        self.assertNotIn(prompts.PLAN, goal_text(h.model.requests[1]["body"]))

    def test_plan_lines_cannot_pass_as_headings_or_commands(self):
        lines = prompts.plan_lines("## Plan\n**1.** `key cmd+s`\n\n- Done when: saved\n" + "x" * 5000)
        self.assertEqual(lines[:2], ["  1. key cmd+s", "  Done when: saved"])
        self.assertTrue(all(l.startswith("  ") and "\n" not in l and len(l) <= 302 for l in lines))
        self.assertLessEqual(sum(len(l) for l in lines), 1400 + 2 * len(lines))


class EmptyDone(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_done_with_nothing_said_is_checked_against_the_goal(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(["key cmd+a", "I still need to look at the other windows.\ndone", 'done "all selected"'][min(n, 3) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor"})
        r = h.pilot.say("select everything here")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertEqual(len(h.model.requests), 3)                       # the empty done did not end the task
        self.assertIn(prompts.DONE_CHECK, last_user_text(h.model.requests[2]["body"]))
        self.assertEqual(done["summary"], "all selected")

    def test_silent_twice_is_not_reported_as_done(self):
        """Live: "Done." was what the person heard about a book that still had its blank page."""
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(["key cmd+a", "I still need to find the blank page.\ndone"][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor"})
        done = h.wait_done(h.pilot.say("tidy this up")["task_id"], timeout=20)
        self.assertFalse(done["ok"], done)
        self.assertIn("without being sure", done["summary"])
        self.assertIn("find the blank page", done["summary"])


def write_pdf(path, pages):
    """A small PDF with one line of text to a page ("" for an empty page)."""
    objs = ["<< /Type /Catalog /Pages 2 0 R >>", "", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for t in pages:
        stream = "BT /F1 18 Tf 72 700 Td (%s) Tj ET" % t if t else ""
        kids.append("%d 0 R" % (len(objs) + 1))
        objs.append("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents %d 0 R "
                    "/Resources << /Font << /F1 3 0 R >> >> >>" % (len(objs) + 2))
        objs.append("<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream))
    objs[1] = "<< /Type /Pages /Kids [%s] /Count %d >>" % (" ".join(kids), len(pages))
    out, at = "%PDF-1.4\n", []
    for i, o in enumerate(objs):
        at.append(len(out))
        out += "%d 0 obj\n%s\nendobj\n" % (i + 1, o)
    xref = len(out)
    out += "xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1) + "".join("%010d 00000 n \n" % x for x in at)
    out += "trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    with open(path, "wb") as f:
        f.write(out.encode("latin-1"))


class PdfSearch(unittest.TestCase):
    """PDFs are read page by page, so a page can be found by what it says."""
    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)

    def path(self, name):
        return os.path.join(self.dir, name)

    def test_a_large_folder_does_not_keep_a_small_one_from_being_read(self):
        """Live: ~/Documents was searched beside the task's own folder and used up the time for both."""
        from unittest import mock
        big, small = os.path.join(self.dir, "big"), os.path.join(self.dir, "small", "a", "b")
        os.makedirs(small)
        for i in range(12):
            os.makedirs(os.path.join(big, "d%02d" % i))
            with open(os.path.join(big, "d%02d" % i, "slow.txt"), "w") as f:
                f.write("nothing")
        with open(os.path.join(small, "note.txt"), "w") as f:
            f.write("Quillfeather Partners")
        real = loop.file_search.read_text

        def slow(path, *a):
            if path.endswith("slow.txt"):
                time.sleep(0.05)
            return real(path, *a)
        with mock.patch.object(loop.file_search, "read_text", slow):
            res = loop.file_search.search("quillfeather partners", [big, os.path.join(self.dir, "small")], budget_ms=250)
        self.assertTrue(res.stopped)
        self.assertEqual([os.path.basename(h[0]) for h in res.hits], ["note.txt"])

    def test_what_is_only_in_icloud_is_never_opened(self):
        from unittest import mock
        for name in ("plan.txt", "budget agreed.txt"):
            with open(os.path.join(self.dir, name), "w") as f:
                f.write("budget agreed")
        with mock.patch.object(loop.file_search, "in_cloud", lambda st: True), \
                mock.patch.object(loop.file_search, "read_text", side_effect=AssertionError("opened")):
            res = loop.file_search.search("budget agreed", [self.dir])
        self.assertEqual([os.path.basename(h[0]) for h in res.hits], ["budget agreed.txt"])     # by its name
        self.assertIn("in iCloud only", loop.file_search.render(res, "budget agreed"))

    def test_words_in_a_pdf_are_found_with_their_page(self):
        write_pdf(self.path("Minutes.pdf"), ["Agenda", "Budget agreed", "Any other business"])
        write_pdf(self.path("Other one.pdf"), ["Nothing here"])
        res = loop.file_search.search("budget  AGREED", [self.dir])
        self.assertEqual([(os.path.basename(p), k) for p, k, _ in res.hits], [("Minutes.pdf", "text")])
        self.assertIn("page 2 of 3", loop.file_search.render(res, "budget agreed"))
        self.assertEqual((res.read, res.unread), (2, {}))

    def test_what_cannot_be_read_is_said(self):
        write_pdf(self.path("Scan.pdf"), ["", ""])
        with open(self.path("Broken.pdf"), "wb") as f:
            f.write(b"not a pdf")
        res = loop.file_search.search("budget", [self.dir])
        self.assertEqual((res.hits, res.unread), ([], {"pdf": 2}))
        self.assertIn("2 .pdf", loop.file_search.render(res, "budget"))

    def test_nothing_is_started_when_there_is_no_pdf(self):
        with open(self.path("a.txt"), "w") as f:
            f.write("budget")
        real = loop.file_search.subprocess.run
        loop.file_search.subprocess.run = lambda *a, **k: self.fail("started a program")
        self.addCleanup(setattr, loop.file_search.subprocess, "run", real)
        self.assertEqual(len(loop.file_search.search("budget", [self.dir]).hits), 1)


class FinderSearchSeen(unittest.TestCase):
    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp(prefix="pilot-seen-"))
        os.makedirs(os.path.join(self.dir, "Mail"))
        with open(os.path.join(self.dir, "Mail", "thread.txt"), "w") as f:
            f.write("Forwarded: the Quillfeather Partners renewal.")

    def tearDown(self):
        shutil.rmtree(self.dir, ignore_errors=True)
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _look(self, bundle, value):
        ob = Observation()
        ob.app = {"name": "Files", "bundle_id": bundle}
        ob.window = {"title": "Searching", "document": self.dir}
        ob.candidates = [Candidate(1, {"id": "s", "role": "AXTextField", "title": "search", "value": value,
                                       "frame": [0, 0, 200, 20], "actions": [], "enabled": True})]
        return ob

    def test_a_search_showing_in_finder_is_answered_from_the_disk_once(self):
        self.h = h = Harness(lambda body, idx, srv: chunks('done "ok"'))
        task = Task("gather the papers", "text", "t1", 0.0)
        h.pilot._finder_search_seen(task, self._look("com.apple.finder", "Quillfeather Partners"))
        self.assertEqual(len(task.notes), 1)
        self.assertIn("an index that can be off", task.notes[0])
        self.assertIn("Mail/thread.txt", task.notes[0])
        self.assertEqual(task.recent, [])                                # nothing the planner did
        h.pilot._finder_search_seen(task, self._look("com.apple.finder", "Quillfeather Partners"))
        self.assertEqual(len(task.notes), 1)                             # said once
        other = Task("gather the papers", "text", "t2", 0.0)
        h.pilot._finder_search_seen(other, self._look("com.example.browser", "Quillfeather Partners"))
        h.pilot._finder_search_seen(other, self._look("com.apple.finder", "Qu"))
        self.assertEqual(other.notes, [])                                # another app's search field, or two letters


class DoubtedDone(unittest.TestCase):
    """A done is checked before it ends the task when its report cannot be true or comes too soon."""

    def setUp(self):
        self.dir = os.path.realpath(tempfile.mkdtemp(prefix="pilot-done-"))
        os.makedirs(os.path.join(self.dir, "Bench", "Sorted"))
        for n in ("interview.wav", os.path.join("Sorted", "notes.txt")):
            with open(os.path.join(self.dir, "Bench", n), "w") as f:
                f.write("x")
        self.places = {'Player window "interview.wav"': os.path.join(self.dir, "Bench", "interview.wav")}

    def tearDown(self):
        shutil.rmtree(self.dir, ignore_errors=True)

    def test_a_report_naming_a_file_that_was_never_made_is_doubted(self):
        from pilot.loop import _done_doubt
        d = _done_doubt("Trimmed interview.wav and exported interview.m4a to the Bench folder.", self.places, None, 3, 5, 8)
        self.assertEqual(d, ("missing", ["interview.m4a"]))
        open(os.path.join(self.dir, "Bench", "interview.m4a"), "w").close()
        self.assertEqual(_done_doubt("Exported interview.m4a; notes.txt is in Sorted.", self.places, None, 3, 5, 8), (None, []))
        # a site, a version or a time is not a file, and with no folder seen nothing is looked for
        self.assertEqual(_done_doubt("Opened example.com on version 26.5.2 at 3.5s.", self.places, None, 3, 5, 8), (None, []))
        self.assertEqual(_done_doubt("Exported clip.m4a.", {}, None, 3, 5, 8), (None, []))

    def test_a_file_whose_name_has_spaces_is_not_missing(self):
        from pilot.loop import _done_doubt
        said = "Trimmed it and exported Interview copy.m4a to the Bench folder."
        self.assertEqual(_done_doubt(said, self.places, None, 3, 5, 8), ("missing", ["copy.m4a"]))
        open(os.path.join(self.dir, "Bench", "interview copy.m4a"), "w").close()
        self.assertEqual(_done_doubt(said, self.places, None, 3, 5, 8), (None, []))
        # another file that only ends the same way does not stand in for it
        self.assertEqual(_done_doubt("Exported talk copy.m4a.", self.places, None, 3, 5, 8), ("missing", ["copy.m4a"]))

    def test_a_search_can_name_its_folder(self):
        from pilot.loop import _search_place
        dirs = ["/tmp/x/Bench", "/tmp/x/Notes"]
        self.assertEqual(_search_place("interview copy.m4a in Bench", dirs), ("interview copy.m4a", "/tmp/x/Bench"))
        self.assertEqual(_search_place('"quarter plan" in the "Notes" folder', dirs), ("quarter plan", "/tmp/x/Notes"))
        self.assertEqual(_search_place("made in Italy", dirs), ("made in Italy", None))

    def test_a_folder_may_be_given_by_its_whole_path(self):
        """Live: `search "chapter" in "/a/long/path"` was refused for its length, and the turn was lost."""
        from pilot.actions import InvalidAction, parse_reply
        from pilot.loop import _search_place
        with tempfile.TemporaryDirectory() as d:
            deep = os.path.join(d, "a" * 60, "b" * 60, "Bench")
            os.makedirs(deep)
            _, acts = parse_reply('Looking for them.\nsearch "chapter" in "%s"' % deep)
            self.assertEqual(acts[0]["do"], "search")
            self.assertEqual(_search_place(acts[0]["query"], [d]), ("chapter", os.path.realpath(deep)))
            self.assertEqual(_search_place('x in "/private/etc"', [d])[1], None)      # nowhere this task has been
        with self.assertRaises(InvalidAction):
            parse_reply('search "%s"' % ("w" * 121))

    def test_the_home_folder_does_not_take_the_place_of_the_folders_in_it(self):
        from pilot.loop import Task
        h = Harness(lambda body, idx, srv: chunks('done "ok"'))
        self.addCleanup(h.close)
        task = Task("find it", "text", "t1", 0.0)
        task.places = {'folder "me"': os.path.expanduser("~"), 'folder "Bench"': os.path.join(self.dir, "Bench")}
        seen = []
        import pilot.loop as loop
        real = loop.file_search.search
        loop.file_search.search = lambda q, roots, **kw: (seen.append((q, list(roots))), real(q, roots, **kw))[1]
        try:
            cur = h.pilot._observe() if hasattr(h.pilot, "_observe") else None
            cur = cur or type("O", (), {"window": None, "app": {}})()
            cur.window = None
            h.pilot._search_files(task, cur, {"query": "interview"})
        finally:
            loop.file_search.search = real
        self.assertEqual(seen, [("interview", [os.path.join(self.dir, "Bench")])])
        self.assertIn("interview.wav", task.notes[-1])

    def test_a_done_before_half_the_plan_was_run_is_doubted_and_a_plan_has_no_done_step(self):
        from pilot.loop import _done_doubt
        plan = ["%d. step" % i for i in range(1, 9)]
        self.assertEqual(_done_doubt("All finished.", self.places, plan, 3, 5, 8), ("early", []))
        self.assertEqual(_done_doubt("All finished.", self.places, plan, 4, 5, 8), (None, []))
        self.assertEqual(_done_doubt("", self.places, None, 9, 2, 8), ("empty", []))
        self.assertEqual(_done_doubt("All finished.", self.places, None, 9, 8, 8), ("long", []))

    def test_the_words_a_goal_asks_to_have_written(self):
        from pilot.loop import _to_write
        self.assertEqual(_to_write("Crop it, write APPROVED on it in red, and export the result as a JPEG."), ["APPROVED"])
        self.assertEqual(_to_write('Add the title "Harbor Notes" and type \u201csee you\u201d below.'), ["Harbor Notes", "see you"])
        self.assertEqual(_to_write("Add PDF copies of the report and put it in the Sorted folder. What does the README say?"), [])
        lines = prompts.plan_lines("Plan:\n1. Player: menu Edit > Trim\n2. Player: done — the file is there.\n3. Done.\n"
                                   "Done when: the file is there.")
        self.assertEqual([l.strip() for l in lines], ["1. Player: menu Edit > Trim", "Done when: the file is there."])


class WindowDragged(unittest.TestCase):
    def test_a_drag_that_only_moved_the_window_is_said_so(self):
        from pilot.loop import _window_moved

        class Ob(object):
            def __init__(self, title, frame):
                self.window = {"title": title, "frame": frame}
        before = ("interview.wav", [50, 81, 710, 135])
        told = _window_moved(before, Ob("interview.wav", [152, 81, 710, 135]))
        self.assertIn("moved the window itself (+102 across, +0 down)", told)
        self.assertIsNone(_window_moved(before, Ob("interview.wav", [50, 81, 710, 135])))      # it stayed
        self.assertIsNone(_window_moved(before, Ob("interview.wav", [50, 81, 900, 300])))      # resized: not a move
        self.assertIsNone(_window_moved(before, Ob("Untitled", [152, 81, 710, 135])))          # another window
