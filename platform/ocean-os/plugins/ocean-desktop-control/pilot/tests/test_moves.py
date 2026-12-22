"""Replies the planner really wrote, that the pilot used to throw away."""
import json
import os
import time
import unittest

from pilot.actions import (InvalidAction, normalise_combo, parse_command_line, parse_reply, validate,
                           why_not_a_command)
from pilot.menus import resolve, split_path, top_titles
from pilot.observe import Observation
from pilot.risk import classify
from pilot.tests.helpers import Harness, chunks, find, goal_text, has_image, last_user_text


class Commands(unittest.TestCase):
    def acts(self, text):
        return parse_reply(text)[1]

    def test_a_click_with_a_key_held_in_every_spelling(self):
        want = [{"do": "click", "target": 28},
                {"do": "click", "modifiers": ["cmd"], "target": 30},
                {"do": "click", "modifiers": ["cmd"], "target": 32}]
        for text in ("click 28 ; key cmd+click 30 ; key cmd+click 32",     # as written in a live run
                     "click 28 ; cmd+click 30 ; click 32 cmd",
                     "click 28 ; press 30 cmd ; command+click 32"):
            self.assertEqual(self.acts(text), want, text)
        self.assertEqual(self.acts("click 467,520 cmd+shift"),
                         [{"do": "click", "modifiers": ["cmd", "shift"], "target": {"x": 467, "y": 520}}])
        self.assertEqual(self.acts("rclick 9 ctrl")[0]["modifiers"], ["ctrl"])

    def test_a_modifier_is_not_taken_from_ordinary_words(self):
        with self.assertRaises(InvalidAction):
            parse_reply("click 5 the button")
        with self.assertRaises(InvalidAction):
            parse_reply("key cmd+click")                # no target: not a command
        self.assertEqual(self.acts("press cmd+shift+g"), [{"do": "key", "combo": "cmd+shift+g"}])

    def test_keys_by_their_everyday_names(self):
        for said, combo in (("cmd+plus", "cmd+shift+="), ("cmd++", "cmd+shift+="), ("cmd+minus", "cmd+-"),
                            ("cmd+comma", "cmd+,"), ("cmd+shift+greater", "cmd+shift+."),
                            ("cmd+shift+period", "cmd+shift+."), ("cmd+less", "cmd+shift+,"),
                            ("cmd+=", "cmd+="), ("cmd+shift+g", "cmd+shift+g"), ("return", "return")):
            self.assertEqual(normalise_combo(said), combo, said)
        self.assertEqual(self.acts("press 7 ; key cmd+shift+greater ; key cmd+s"),   # as written in a live run
                         [{"do": "press", "target": 7}, {"do": "key", "combo": "cmd+shift+."},
                          {"do": "key", "combo": "cmd+s"}])

    def test_a_bad_command_keeps_the_good_ones_before_it(self):
        acts = self.acts("click 3 ; frobnicate 9 ; key return")
        self.assertEqual(acts[0], {"do": "click", "target": 3})
        self.assertEqual(acts[1]["do"], "_rejected")
        self.assertEqual(acts[1]["text"], "frobnicate 9")
        self.assertEqual(len(acts), 2)                  # nothing after the bad one
        for prose in ("frobnicate 9 ; click 3", "Click on the Save button; then type the name"):
            with self.assertRaises(InvalidAction):      # the first command decides
                parse_reply(prose)

    def test_why_a_reply_did_not_run(self):
        self.assertEqual(why_not_a_command("Bigger now.\nkey cmd+shift+bigger ; key cmd+s"),
                         "`key cmd+shift+bigger` is not valid: unsupported key combo")
        self.assertIsNone(why_not_a_command("Just a sentence."))


class Loop(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_a_held_key_click_is_a_real_click_with_the_key(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks("click %d ; key cmd+click %d" % (find(body, "notes.txt"), find(body, "report.pdf")))
            return chunks('done "Both selected."')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("select notes and the report")
        done = h.wait_done(r["task_id"], timeout=15)
        self.assertTrue(done["ok"], done)
        held = [x for x in h.input_log() if x["method"] == "click" and x["params"].get("modifiers")]
        self.assertEqual([x["params"]["modifiers"] for x in held], [["cmd"]])
        self.assertEqual(held[0]["status"], "ok")
        steps = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("event") == "step"]
        self.assertTrue(any("+cmd" in (s.get("action") or {}).get("desc", "") for s in steps), steps)

    def test_the_good_start_of_a_reply_runs_and_the_rest_is_named(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(["key cmd+a ; frobnicate 9 ; key return", 'done "ok"'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say("tidy up the wording of this note")
        done = h.wait_done(r["task_id"], timeout=15)
        self.assertTrue(done["ok"], done)
        keys = [x["params"]["combo"] for x in h.input_log() if x["method"] == "key" and x["status"] == "ok"]
        self.assertEqual(keys, ["cmd+a"])               # the Return after the bad command never ran
        self.assertIn("I ran your commands up to `frobnicate 9`", last_user_text(h.model.requests[1]["body"]))

    def test_a_fresh_instruction_ends_a_task_left_waiting(self):
        """A task left on an unanswered question took the next instruction as
        its answer, and every later benchmark task with it."""
        def rule(body, idx, srv):
            if "second thing" in goal_text(body):
                return chunks('done "Second done."')
            return chunks('ask "Which one?"')
        self.h = h = Harness(rule)
        r1 = h.pilot.say("do the first thing")
        t_end = time.time() + 10
        while time.time() < t_end and not (h.pilot.task is not None and h.pilot.task.waiting_answer):
            time.sleep(0.05)
        self.assertTrue(h.pilot.task is not None and h.pilot.task.waiting_answer)
        r2 = h.pilot.say("do the second thing", fresh=True)
        self.assertNotEqual(r2["task_id"], r1["task_id"])
        d1 = h.wait_done(r1["task_id"], timeout=10)
        self.assertFalse(d1["ok"])
        d2 = h.wait_done(r2["task_id"], timeout=15)
        self.assertTrue(d2["ok"], d2)
        self.assertNotIn("first thing", self._second(h))

    def _second(self, h):
        for q in h.model.requests:
            if "second thing" in goal_text(q["body"]):
                return goal_text(q["body"]) + "\n" + last_user_text(q["body"])
        return "first thing"      # no such request: fail


BAR = [{"title": "Apple", "items": [{"title": "About This Mac", "enabled": True},
                                     {"title": "Log Out Sam\u2026", "enabled": True}]},
       {"title": "Finder", "items": [{"title": "Empty Trash\u2026", "enabled": False}]},
       {"title": "File", "items": [
           {"title": "New Folder", "enabled": True, "shortcut": "cmd+shift+n"},
           {"title": "New Folder with Selection (2 Items)", "enabled": True},
           {"title": "Compress \u201cLogs\u201d", "enabled": True},
           {"title": "Compress \u201cLogs\u201d", "enabled": True, "alternate": True},
           {"title": "Move to Trash", "enabled": True}]},
       {"title": "Edit", "items": [{"title": "Find", "enabled": True, "submenu": [
           {"title": "Find\u2026", "enabled": True},
           {"title": "Find and Replace\u2026", "enabled": True, "shortcut": "cmd+alt+f"}]}]},
       {"title": "Help", "items": []}]


class MenuNames(unittest.TestCase):
    def got(self, text):
        return resolve(BAR, split_path(text))

    def test_the_real_title_however_the_command_was_named(self):
        zip_ = ["File", "Compress \u201cLogs\u201d"]
        for text in ("File > Compress", "Compress", "file > compress", "Finder > Compress", "File \u2192 Compress"):
            self.assertEqual(self.got(text).get("path"), zip_, text)     # the alternate copy is not a second item
        self.assertEqual(self.got("File > New Folder")["path"], ["File", "New Folder"])            # exact wins
        self.assertEqual(self.got("File > New Folder with Selection")["path"][1],
                         "New Folder with Selection (2 Items)")
        far = ["Edit", "Find", "Find and Replace\u2026"]
        for text in ("Edit > Find > Find and Replace", "Edit > Find and Replace", "Find and Replace..."):
            self.assertEqual(self.got(text).get("path"), far, text)
        self.assertEqual(self.got("Edit > Find and Replace")["shortcut"], "cmd+alt+f")

    def test_what_it_will_not_guess(self):
        r = self.got("File > New")
        self.assertEqual(r["error"], "ambiguous")
        self.assertEqual(len(r["candidates"]), 2)
        r = self.got("File > Frob")
        self.assertEqual(r["error"], "not_found")
        self.assertIn("Move to Trash", r["candidates"])
        self.assertEqual(self.got("Edit > Find")["error"], "not_found")      # a submenu is not a command
        self.assertFalse(self.got("Empty Trash")["enabled"])
        self.assertEqual(top_titles(BAR), ["Finder", "File", "Edit"])

    def test_the_planners_own_mark_does_not_put_a_card_on_a_plain_save(self):
        ob = Observation()
        ob.app, ob.window, ob.candidates, ob.by_idx = {"name": "TextEdit", "pid": 1}, {"title": "Setup checklist.rtf"}, [], {}

        def tier(line):
            return classify(validate(parse_reply(line)[1][0], ob), None, ob).tier
        self.assertEqual(tier("key cmd+s !medium"), "low")
        self.assertEqual(tier("key cmd+s"), "low")
        self.assertEqual(tier("key cmd+s !high"), "high")            # a high mark is always kept
        self.assertEqual(tier("key cmd+w !medium"), "medium")        # and a medium one on anything else
        self.assertEqual(tier("key cmd+delete !medium"), "medium")

    def test_a_menu_command_is_rated_by_its_real_title(self):
        ob = Observation()
        ob.app, ob.window, ob.candidates, ob.by_idx = {"name": "Finder", "pid": 1}, {"title": "Bench"}, [], {}

        def tier(path):
            return classify(validate({"do": "menu", "path": path}, ob), None, ob).tier
        for path in (["File", "Compress \u201cLogs\u201d"], ["File", "New Folder with Selection (2 Items)"],
                     ["File", "Tags\u2026"], ["Edit", "Find", "Find and Replace\u2026"], ["Format", "Font", "Bold"],
                     ["Tools", "Rotate Left"], ["File", "Save\u2026"], ["File", "Print\u2026"],
                     ["Apple", "About This Mac"], ["Apple", "System Settings\u2026"], ["View", "as List"]):
            self.assertEqual(tier(path), "low", path)
        for path in (["File", "Move to Trash"], ["TextEdit", "Quit TextEdit"], ["File", "Print"],
                     ["File", "Revert To"], ["File", "Eject \u201cUSB\u201d"]):
            self.assertEqual(tier(path), "medium", path)
        for path in (["Finder", "Empty Trash\u2026"], ["File", "Delete Immediately\u2026"],
                     ["Apple", "Restart\u2026"], ["Apple", "Shut Down\u2026"], ["Apple", "Log Out Sam\u2026"],
                     ["Apple", "Sleep"], ["Apple", "Lock Screen"], ["Apple", "Force Quit\u2026"],
                     ["Message", "Send"], ["Script", "Run"], ["Safari", "Clear History\u2026"],
                     ["Mailbox", "Erase Deleted Items"]):
            self.assertEqual(tier(path), "high", path)

    def test_a_menu_command_in_every_spelling(self):
        self.assertEqual(parse_reply('menu "File > Compress"')[1], [{"do": "menu", "path": ["File", "Compress"]}])
        self.assertEqual(parse_reply("menu File > New Folder with Selection")[1][0]["path"],
                         ["File", "New Folder with Selection"])
        self.assertEqual(parse_reply('menu "Compress"')[1][0]["path"], ["Compress"])
        for prose in ("menu bar shows File", "menu Compress", 'menu "A > B > C > D"'):
            with self.assertRaises(InvalidAction):
                parse_reply(prose)


class MenuLoop(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, say, front="Files"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": front})
        r = h.pilot.say(say)
        return h, r, h.wait_done(r["task_id"], timeout=15)

    def test_select_then_a_menu_command_by_name(self):
        h, r, done = self._run([lambda b: 'click %d ; menu "File > Compress"' % find(b, "report.pdf"),
                                'done "Zipped."'], "zip the report")
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["menu_pressed"], ["File > Compress \u201creport.pdf\u201d"])
        sent = [x for x in h.input_log() if x["method"] == "menu_press"]
        self.assertTrue(sent[0]["params"]["exact"])                 # the rated title, or nothing
        self.assertEqual([e for e in h.events if e["event"] == "review"], [])
        self.assertIn("Menus: Files, File, Edit", last_user_text(h.model.requests[0]["body"]))

    def test_a_greyed_out_command_is_not_pressed_and_says_why(self):
        h, r, done = self._run(['menu "File > Compress"', 'done "Could not."'], "zip it")
        self.assertEqual(h.world()["menu_pressed"], [])
        self.assertIn("greyed out", last_user_text(h.model.requests[1]["body"]))

    def test_a_wrong_name_gets_the_menus_contents(self):
        h, r, done = self._run(['menu "File > Archive"', 'done "Could not."'], "zip it")
        self.assertEqual(h.world()["menu_pressed"], [])
        note = last_user_text(h.model.requests[1]["body"])
        self.assertIn('no menu command "File > Archive"', note)
        self.assertIn("New Folder with Selection", note)

    def test_naming_a_whole_menu_lists_what_is_in_it(self):
        h, r, done = self._run(['menu "File"', 'menu "File"', 'done "Looked."'], "what can the File menu do")
        self.assertEqual(h.world()["menu_pressed"], [])
        note = last_user_text(h.model.requests[1]["body"])
        self.assertIn("The File menu of Files has: ", note)
        self.assertIn("New Folder with Selection", note)
        self.assertIn("(greyed out)", note)                         # Compress, with nothing selected
        self.assertNotIn("no menu command", note)
        self.assertNotIn("You asked this before", note)
        self.assertIn("You asked this before", last_user_text(h.model.requests[2]["body"]))

    def test_a_menus_name_is_the_menu_for_press_and_find_too(self):
        """Live: `press "Window"` was answered three times with controls that have the word in their name."""
        for line in ('press "File"', 'click "Edit menu"', 'find "File"'):
            with self.subTest(line):
                h, r, done = self._run([line, 'done "Looked."'], "what can that menu do")
                note = last_user_text(h.model.requests[1]["body"])
                self.assertIn("menu of Files has: ", note)
                self.assertNotIn("Use a name or a number", note)
                self.assertEqual((h.world()["menu_pressed"], h.input_log()), ([], []))
                h.close()

    def test_a_control_with_a_menus_name_is_still_pressed(self):
        h = self.h = Harness(lambda b, i, s: chunks(['press "Edit"', 'done "ok"'][min(i, 1)]))
        h.fake("_fake.config", {"documents": {}})
        from pilot.tests.test_units import el, obs
        ob = obs([el(1, "AXButton", "Edit"), el(2, "AXButton", "Done")], app="Files")
        from pilot.loop import Task
        task = Task("tidy", "text", "t", 0.0)
        out = h.pilot._resolve_name(task, ob, {"do": "press", "name": "Edit"}, 0, [h.pilot.epoch], [ob])
        self.assertEqual(out[0]["target"], 1)

    def test_when_thinking_runs_out_of_time_the_second_try_just_answers(self):
        """Live, on a busy machine: a minute of thinking gave nothing, and the same again took another."""
        def rule(body, idx, srv):
            slow = body.get("reasoning_effort") not in (None, "none")
            return chunks('done "Answered."', delay=3.0 if slow else 0.0)
        self.h = h = Harness(rule, think_always=True, model_timeout_s=5.0, model_total_timeout_s=1.0)
        t0 = time.monotonic()
        done = h.wait_done(h.pilot.say("answer me")["task_id"], timeout=15)
        self.assertTrue(done["ok"], done)
        efforts = [r["body"].get("reasoning_effort") for r in h.model.requests]
        self.assertEqual((efforts[0], efforts[1]), (h.pilot.cfg.stuck_reasoning, "none"))
        self.assertLess(time.monotonic() - t0, 12)

    def test_a_question_asked_twice_is_thought_about(self):
        """25 of 206 recorded tasks ended with the same command three times running."""
        for line in ('find "compress"', 'menu "File"', 'search "report"'):
            with self.subTest(line):
                h, r, done = self._run([line, line, 'done "Looked."'], "what is there")
                efforts = [q["body"].get("reasoning_effort") for q in h.model.requests][:3]
                self.assertEqual(efforts, ["none", "none", h.pilot.cfg.stuck_reasoning])
                h.close()

    def test_a_loose_name_is_rated_by_the_item_it_really_is(self):
        """`Restart` names `Restart…`, and `Empty Trash` the real item: the
        card is raised on the real title, and nothing is pressed without a yes."""
        h, r, done = self._run(['menu "Restart"', 'done "Stopped."'], "restart the computer")
        cards = [e for e in h.events if e["event"] == "review"]
        self.assertEqual([c["risk"] for c in cards], ["high"])
        self.assertEqual(h.world()["menu_pressed"], [])


class Stuck(unittest.TestCase):
    """A planner that cannot see its step worked sends it again, forever."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_counting_repeats(self):
        from pilot.loop import _repeats
        def on(sig, *keys):
            return [(k, sig) for k in keys]
        a, b, c = "click|1|None|None|", "key|None|None|cmd+up|", "key|None|None|shift+cmd+right|"
        self.assertEqual(_repeats(on("s", a, b, c)), 1)
        self.assertEqual(_repeats(on("s", a, b, c) * 3), 3)
        self.assertEqual(_repeats(on("s0", "x|1|None|None|") + on("s", a, b, c) * 4), 4)
        self.assertEqual(_repeats(on("s", a) * 5), 1)           # one move repeated is counted where it is chosen
        self.assertEqual(_repeats(on("s", a, b) * 5), 5)
        # the same moves on a screen that changes each time are work, not a ring
        self.assertEqual(_repeats([p for i in range(5) for p in on("s%d" % i, a, b)]), 1)
        down, scroll = "key|None|None|down|", "scroll|3|None|None|"
        self.assertEqual(_repeats(on("s", down, scroll) * 9), 1)   # reading a long page is not being stuck
        self.assertEqual(_repeats(on("s", a, b) * 2 + on("s", c)), 1)

    def test_the_same_commands_again_and_again_end_the_task(self):
        def rule(body, idx, srv):
            srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks("key cmd+a ; key cmd+c")
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        h.pilot.say("tidy up the wording of this note")
        h.wait_event(lambda e: e.get("event") == "caption" and
                     "keep repeating the same steps" in (e.get("text") or ""), timeout=30)
        self.assertEqual(len(h.model.requests), 5)
        self.assertIn("the same commands 3 times in a row", last_user_text(h.model.requests[3]["body"]))

    def _editor(self, replies):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        return h, h.pilot.say("tidy up the wording of this note")

    def test_select_all_and_then_the_next_step_is_not_being_stuck(self):
        """Live: select-all twice on its own, then "select all, delete", and the task ended as
        stuck on the select-all with the delete never sent."""
        h, r = self._editor(["key cmd+a", "key cmd+a", "key cmd+a ; key cmd+c", 'done "Copied."'])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertIn("cmd+c", [x["params"].get("combo") for x in h.input_log() if x["method"] == "key"])
        self.assertIn("It is still selected", last_user_text(h.model.requests[1]["body"]))
        self.assertNotIn("did not change the screen; try something different", last_user_text(h.model.requests[2]["body"]))
        self.assertNotIn("It is still selected", last_user_text(h.model.requests[3]["body"]))   # it was not the last step

    def test_a_repeat_with_more_behind_it_is_not_being_stuck(self):
        h, r = self._editor(["key cmd+left", "key cmd+left", "key cmd+left ; key cmd+c", 'done "Copied."'])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertIn("cmd+c", [x["params"].get("combo") for x in h.input_log() if x["method"] == "key"])

    def test_one_reply_that_asks_for_a_move_several_times_chose_it_once(self):
        """Live: one reply pressing Previous to step back through the matches of a search on a page
        was ended as "trying the same thing" partway through."""
        h, r = self._editor(["key down ; key down ; key down ; key down ; key down ; key down", 'done "Read."'])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertEqual([x["params"].get("combo") for x in h.input_log() if x["method"] == "key"].count("down"), 6)
        self.assertNotIn("not getting you there", last_user_text(h.model.requests[1]["body"]))

    def test_an_impossible_command_sent_three_times_ends_the_task(self):
        """Live: a small model sent a number that was not on the list four times, over 20 seconds."""
        h, r = self._editor(["click 977"])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertFalse(done["ok"])
        self.assertIn("isn't possible here", done["summary"])
        self.assertEqual(len(h.model.requests), 3)
        self.assertIn("sent that twice", last_user_text(h.model.requests[2]["body"]))

    def test_done_before_anything_was_done_is_questioned_once(self):
        """Live: a sum to be worked out in the calculator was done in its head and reported "as shown
        in the Calculator"."""
        def run(replies):
            def rule(body, idx, srv):
                n = srv.state["n"] = srv.state.get("n", 0) + 1
                return chunks(replies[min(n, len(replies)) - 1])
            self.h = h = Harness(rule, done_untouched_check=True)
            h.fake("_fake.front", {"app": "Editor", "focus": "text"})
            return h, h.wait_done(h.pilot.say("work it out in the editor")["task_id"], timeout=20)
        h, done = run(['done "391, as shown."', "key cmd+c", 'done "391."'])
        self.assertIn("no command has run in this task", last_user_text(h.model.requests[1]["body"]))
        self.assertEqual((done["ok"], done["summary"], done["steps"]), (True, "391.", 1))
        h.close()
        h, done = run(['done "Two windows are open."'])       # a question about the screen: said again, it stands
        self.assertEqual((done["ok"], len(h.model.requests)), (True, 2))

    def test_a_request_knows_the_ones_before_the_last(self):
        """Live: "put them in the spreadsheet" meant one made four requests before."""
        self.h = h = Harness(lambda b, i, s: chunks('done "Made Book.xlsx."' if i == 0 else 'done "Looked."'), auto_context_s=900)
        for said in ("make a spreadsheet", "look up the scores", "put them in the spreadsheet"):
            h.wait_done(h.pilot.say(said)["task_id"], timeout=20)
        goal = goal_text(h.model.requests[-1]["body"])
        self.assertIn('"make a spreadsheet" -> done: Made Book.xlsx.', goal)
        self.assertEqual(goal.count("look up the scores"), 1)       # the last one is told in full, once

    def test_a_missing_app_is_named_with_what_there_is_instead(self):
        h, r = self._editor(['open "Numberz"', 'done "It is not here."'])
        h.wait_done(r["task_id"], timeout=20)
        said = last_user_text(h.model.requests[1]["body"])
        self.assertIn('no app called "Numberz"', said)
        self.assertIn("one of the apps it has", said)

    def test_click_a_box_then_type_is_typing_into_that_box(self):
        """Live, in a PDF form: four boxes were clicked and typed into, and every second one stayed empty."""
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['click "To" ; type "a@example.com" ; click "Subject" ; type "Hello"', 'done "Filled in."'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Mail"})
        done = h.wait_done(h.pilot.say("write to a")["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        steps = [e for e in h.events if e["event"] == "step" and (e["action"] or {}).get("do") == "type"]
        self.assertEqual(len(steps), 2)
        self.assertTrue(all(isinstance(e["action"].get("target"), int) for e in steps), steps)
        mail = h.world()["mail"]
        self.assertEqual((mail["to"], mail["subject"]), ("a@example.com", "Hello"))

    def test_a_thought_that_said_nothing_is_followed_by_a_plain_answer(self):
        def rule(body, idx, srv):
            return chunks("" if body.get("reasoning_effort") == "low" else 'done "Read it."')
        self.h = h = Harness(rule, think_always=True)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        done = h.wait_done(h.pilot.say("read this")["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertEqual([q["body"].get("reasoning_effort") for q in h.model.requests], ["low", "none"])

    def test_an_answer_is_shown_even_with_captions_off(self):
        """Live: a synopsis of 30 emails was done in 8 s, cut at 300 characters and shown nowhere."""
        long = "Thirty emails. " + "One more line about a bill. " * 40
        for goal, reply, word, shown in (("give me a synopsis", long, "tell", 1), ("open the inbox", "The inbox is open.", "do", 0)):
            with self.subTest(goal):
                def rule(body, idx, srv, reply=reply, word=word):
                    return chunks(word if "One word, tell or do" in json.dumps(body) else 'done "%s"' % reply)
                h = Harness(rule, captions=False, show_answers=True)
                try:
                    done = h.wait_done(h.pilot.say(goal)["task_id"], timeout=20)
                    self.assertEqual(done["summary"].strip(), reply.strip())
                    time.sleep(0.4)
                    rows = [x for x in h.pilot.journal.history(done["task_id"]) if x.get("kind") == "answer_shown"]
                    self.assertEqual([x["chars"] for x in rows], [len(done["summary"])] * shown)
                finally:
                    h.close()

    def test_it_can_write_on_the_screen_and_point(self):
        h, r = self._editor(['show "1. Open the File menu\\n2. Pick Export" ; point 1 "start here"', 'done "Shown."'])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        kinds = [x["kind"] for x in h.pilot.journal.history(r["task_id"])]
        self.assertIn("shown", kinds)
        self.assertIn("pointed", kinds)
        self.assertEqual([x for x in h.input_log() if x["method"] in ("click", "key", "type")], [])

    def test_the_same_step_alone_three_times_is(self):
        """It is closed off first, and the planner told to find another way; the person is asked when it comes back."""
        h, r = self._editor(["key cmd+left"])
        h.wait_event(lambda e: e.get("event") == "caption" and "I'm stuck: key cmd+left" in (e.get("text") or ""), timeout=20)
        self.assertEqual(len(h.model.requests), 6)
        self.assertIn("key cmd+left is a dead end", last_user_text(h.model.requests[3]["body"]))

    def test_another_way_after_a_dead_end_finishes_the_task(self):
        h, r = self._editor(["key cmd+left"] * 3 + ["key cmd+c", 'done "Copied."'])
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)

    def test_trashing_the_open_file_is_explained_before_anyone_is_asked(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(["key cmd+delete", 'done "Left it."'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"documents": {"Files": "/Users/sam/Book.pdf"}})
        h.fake("_fake.front", {"app": "Files"})
        h.wait_done(h.pilot.say("take out the second page")["task_id"], timeout=20)
        self.assertEqual([x for x in h.input_log() if x["method"] == "key"], [])
        self.assertEqual([e for e in h.events if e["event"] == "review"], [])
        self.assertIn("moves the whole open file to the Trash", last_user_text(h.model.requests[1]["body"]))

    def test_select_all_alone_for_ever_still_ends(self):
        h, r = self._editor(["key cmd+a"])
        h.wait_event(lambda e: e.get("event") == "caption" and "What should I do?" in (e.get("text") or "")
                     or "keep repeating" in str(e.get("text") or ""), timeout=30)
        self.assertLessEqual(len(h.model.requests), 9)

    def test_the_selection_is_on_the_planners_screen(self):
        from pilot.observe import Candidate
        ob = Observation()
        ob.app, ob.window = {"name": "TextEdit", "pid": 1}, {"title": "Launch notes"}
        ob.candidates = [Candidate(1, {"id": "t", "role": "AXTextArea", "value": "Launch notes\nBody", "focused": True,
                                       "selection": "Launch notes", "frame": [0, 0, 400, 300]}),
                         Candidate(2, {"id": "p", "role": "AXTextField", "subrole": "AXSecureTextField", "focused": True,
                                       "selection": "hunter2", "frame": [0, 310, 200, 22]})]
        ob.by_idx = {c.idx: c for c in ob.candidates}
        text = ob.to_text([], show_apps=False)
        self.assertIn('[selected text: "Launch notes"]', text)
        self.assertNotIn("hunter2", text)


class WorkingOnPaper(unittest.TestCase):
    """The planner sorts rows or adds figures in its reply before the command. A reply was once
    cut after four such lines and thrown away, and it wrote the same list again."""

    LIST = ("I have the price list. Most expensive first:\n- Standing desk: 489.00\n- Office chair: 342.00\n"
            "- Docking station: 279.00\n- Headset: 219.00\n- Webcam: 99.00\n- Keyboard: 89.00\n")

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_spellings_planners_use_are_commands(self):
        from pilot.actions import parse_command_line, InvalidAction
        for line, want in (('1. click 12', {"do": "click", "target": 12}),
                           ('2) press "Save"', {"do": "press", "name": "Save"}),
                           ('double-click 23 "Downloads"', {"do": "double_click", "name": "Downloads", "num": 23}),
                           ('Double click 23', {"do": "double_click", "target": 23}),
                           ('right-click 7', {"do": "right_click", "target": 7}),
                           ('click on 12', {"do": "click", "target": 12}),
                           ('<key escape>', {"do": "key", "combo": "escape"}),
                           ('activate "Calculator"<!-- /tool_call -->', {"do": "activate", "app": "Calculator"}),
                           ('done \u2014 Sales.csv was imported and exported as "Sales report.pdf".',
                            {"do": "done", "summary": "Sales.csv was imported and exported as 'Sales report.pdf'."}),
                           ('done: the note is saved', {"do": "done", "summary": "the note is saved"})):
            self.assertEqual(parse_command_line(line), [want], line)
        for prose in ("Done - now the chart.", "Done! Each colour now has its values.", "1. Standing desk: 489.00",
                      "press on with the next file", "Double check the total first.", "<b>Sales</b>", "press return",
                      "- Webcam: 99.00", "click on the first empty cell"):
            with self.assertRaises(InvalidAction, msg=prose):
                parse_command_line(prose)

    def test_the_lines_before_a_command_are_its_working(self):
        from pilot.actions import working_of
        w = working_of(self.LIST + 'type "A1" "Standing desk"')
        self.assertTrue(w.startswith("I have the price list."))
        self.assertIn("- Keyboard: 89.00", w)
        self.assertNotIn("type", w)
        self.assertIsNone(working_of('Opening the sheet.\nopen "Numbers"'))          # a status sentence is not working
        self.assertIsNone(working_of({"do": "click"}))
        self.assertLessEqual(len(working_of("\n".join("row %d: %s" % (i, "x" * 200) for i in range(40)))), 900)

    def test_a_long_worked_list_is_not_cut_and_comes_back_on_the_next_look(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks(self.LIST + "press %d" % find(body, "font size"))
            return chunks('done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"size": {"shown": True, "focus": True}})
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say("put the price list in order")
        self.assertTrue(h.wait_done(r["task_id"], timeout=20)["ok"])
        self.assertEqual(len(h.model.requests), 2)                       # the list was not thrown away and asked for again
        self.assertTrue([x for x in h.input_log() if x["method"] in ("ax_focus", "ax_press", "click")])
        second = last_user_text(h.model.requests[1]["body"])
        self.assertIn("Your working from an earlier reply", second)
        self.assertIn("- Keyboard: 89.00", second)


class FieldsThatIgnoreRequests(unittest.TestCase):
    """A form field in a PDF has a press action that does nothing, refuses to be given the
    keyboard, and refuses a value; clicked, the app puts its own editor over it and that takes
    what is typed. A cell's editor takes a value and keeps what it had."""

    def _field(self, **over):
        from pilot.observe import Observation, build_candidates, Frame
        el = {"id": "f1", "role": "AXTextField", "frame": [124, 293, 228, 20], "enabled": True,
              "actions": ["AXScrollToVisible", "AXCancel", "AXPress"]}
        el.update(over)
        ob = Observation()
        ob.app, ob.window, ob.behind = {"name": "Preview", "pid": 9}, {"title": "form.pdf"}, None
        ob.candidates = build_candidates({"elements": [el]}, 120)
        ob.by_idx = {c.idx: c for c in ob.candidates}
        ob.frame = Frame(0, 0, 1000, 1000)
        return ob

    def _run(self, ob, line, client):
        from pilot.actions import execute, ground, validate, parse_reply
        a = validate(dict(parse_reply(line)[1][0]), ob)
        return execute(a, ground(a, ob), client, lambda: None, ob)

    class Client(object):
        def __init__(self, focus="refuses", keyboard=None, applied=None):
            self.sent, self.focus, self.keyboard, self.applied = [], focus, keyboard, applied

        def call(self, method, params, timeout=None):
            from pilot.deskd_client import BadRequest
            self.sent.append(method + (":" + params["combo"] if method == "key" else ""))
            if method == "ax_focus":
                if self.focus == "refuses":
                    raise BadRequest("setting AXFocused failed (-25200)", "bad_request")
                return {"focused": self.focus}
            if method == "ax_set_value":
                return {} if self.applied is None else {"applied": self.applied}
            if method == "keyboard":
                if self.keyboard is None:
                    raise BadRequest("unknown method keyboard", "bad_request")
                return dict(self.keyboard)
            return {"ok": True}

    def test_pressing_it_clicks_it(self):
        ob = self._field()
        cl = self.Client()
        r = self._run(ob, "click 1", cl)
        self.assertEqual((cl.sent, r["via"]), (["ax_focus", "click"], "click"))
        self.assertNotIn("ax_press", cl.sent)
        cl = self.Client(focus=False)            # took the request, left the keyboard where it was
        self.assertEqual((self._run(ob, "press 1", cl)["via"], cl.sent), ("click", ["ax_focus", "click"]))
        cl = self.Client(focus=True)
        self.assertEqual((self._run(ob, "press 1", cl)["via"], cl.sent), ("ax", ["ax_focus"]))

    def test_typing_into_it_goes_through_the_editor_the_app_put_over_it(self):
        ob = self._field()
        cl = self.Client(keyboard={"pid": 9, "role": "AXTextArea", "text": True, "frame": [124, 293, 228, 20]})
        r = self._run(ob, 'type 1 "Ada Lovelace"', cl)
        self.assertTrue(r["ok"])
        self.assertEqual(cl.sent, ["ax_focus", "click", "ax_focus", "keyboard", "key:cmd+a", "type"])

    def test_nothing_is_typed_when_the_keyboard_went_somewhere_else(self):
        from pilot.deskd_client import BadRequest
        ob = self._field()
        for kb in ({"pid": 9, "role": "AXTextArea", "text": True, "frame": [124, 323, 228, 20]},      # the field below
                   {"pid": 9, "role": "AXGroup", "text": False, "frame": [0, 0, 600, 800]},
                   None):                                                                              # a helper that cannot say
            cl = self.Client(keyboard=kb)
            with self.assertRaises(BadRequest):
                self._run(ob, 'type 1 "Ada Lovelace"', cl)
            self.assertNotIn("type", cl.sent)
            self.assertNotIn("key:cmd+a", cl.sent)

    def test_a_value_the_app_took_and_did_not_keep_is_typed_at_the_keyboard(self):
        from pilot.deskd_client import BadRequest
        ob = self._field()
        cl = self.Client(focus=True, applied=False)
        r = self._run(ob, 'type 1 "Webcam"', cl)
        self.assertEqual((cl.sent, r["via"]), (["ax_focus", "ax_set_value", "key:cmd+a", "type"], "key"))
        cl = self.Client(focus=True, applied=True)
        self.assertEqual((self._run(ob, 'type 1 "Webcam"', cl)["via"], cl.sent), ("ax", ["ax_focus", "ax_set_value"]))
        cl = self.Client(focus=True)             # an older helper that does not read the value back
        self.assertEqual(self._run(ob, 'type 1 "Webcam"', cl)["via"], "ax")
        # focus unknown and the value not kept: click, and type only if the editor is then over the field
        cl = self.Client(focus=None, applied=False, keyboard={"pid": 9, "role": "AXTextArea", "text": True,
                                                              "frame": [124, 293, 228, 20]})
        self.assertEqual(self._run(ob, 'type 1 "Webcam"', cl)["via"], "key")
        self.assertEqual(cl.sent, ["ax_focus", "ax_set_value", "click", "keyboard", "key:cmd+a", "type"])
        cl = self.Client(focus=None, applied=False)
        with self.assertRaises(BadRequest):
            self._run(ob, 'type 1 "Webcam"', cl)
        self.assertNotIn("type", cl.sent)


class Typing(unittest.TestCase):
    """Keys land in the field the reply meant, or nowhere. A reply once typed
    a size into a toolbar box that had not taken the keyboard, and its Return
    replaced the selected title of the document."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _editor(self, size_focus, text=None, **cfg):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                if text and "%d" in text:
                    return chunks(text % find(body, "font size"))
                return chunks(text or 'type %d "16" ; key return' % find(body, "font size"))
            return chunks('done "ok"')
        self.h = h = Harness(rule, **cfg)
        h.fake("_fake.config", {"size": {"shown": True, "focus": size_focus}})
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        return h

    def _sent(self, h):
        return [x["method"] + (":" + x["params"].get("combo", "") if x["method"] == "key" else "")
                for x in h.input_log() if x.get("status") != "refused"]

    def test_a_field_that_ignores_a_focus_request_is_clicked_into(self):
        h = self._editor("click")
        r = h.pilot.say("make the text size 16")
        self.assertTrue(h.wait_done(r["task_id"], timeout=20)["ok"])
        w = h.world()
        self.assertEqual(w["size"]["committed"], "16")
        self.assertEqual(w["editor_text"], "")              # Return went to the box, not into the document
        sent = self._sent(h)
        self.assertLess(sent.index("click"), sent.index("type"))
        self.assertNotIn("ax_set_value", sent)

    def test_pressing_such_a_field_then_typing_lands_in_it(self):
        # press N ; type "..." with no field named: the press must really move the keyboard
        h = self._editor("click", text='press %d ; key cmd+a ; type "16" ; key return')
        r = h.pilot.say("make the text size 16")
        self.assertTrue(h.wait_done(r["task_id"], timeout=20)["ok"])
        w = h.world()
        self.assertEqual(w["size"]["committed"], "16")
        self.assertEqual(w["editor_text"], "")              # nothing went into the document
        sent = self._sent(h)
        self.assertLess(sent.index("ax_focus"), sent.index("click"))
        self.assertLess(sent.index("click"), sent.index("type"))

    def test_if_the_click_does_not_give_it_the_keyboard_nothing_is_typed(self):
        h = self._editor("dead")
        r = h.pilot.say("make the text size 16")
        h.wait_done(r["task_id"], timeout=20)
        w = h.world()
        self.assertEqual((w["size"]["value"], w["size"]["committed"], w["editor_text"]), ("12", None, ""))
        sent = self._sent(h)
        self.assertNotIn("type", sent)
        self.assertNotIn("key:return", sent)
        self.assertNotIn("key:cmd+a", sent)
        self.assertIn("did not take the keyboard", last_user_text(h.model.requests[1]["body"]))

    def test_keys_after_typing_into_a_field_are_not_sent_when_the_keyboard_is_elsewhere(self):
        # a helper that does not say whether the focus request took
        h = self._editor("legacy")
        r = h.pilot.say("make the text size 16")
        h.wait_done(r["task_id"], timeout=20)
        w = h.world()
        self.assertEqual(w["editor_text"], "")              # the Return never reached the document
        self.assertNotIn("key:return", self._sent(h))
        self.assertIn("the keyboard is not in the field you typed into",
                      last_user_text(h.model.requests[1]["body"]))

    def test_a_field_that_takes_a_focus_request_gets_its_value_and_its_keys(self):
        h = self._editor("ax")
        r = h.pilot.say("make the text size 16")
        self.assertTrue(h.wait_done(r["task_id"], timeout=20)["ok"])
        w = h.world()
        self.assertEqual((w["size"]["committed"], w["editor_text"]), ("16", ""))
        self.assertIn("ax_set_value", self._sent(h))

    def test_typing_waits_for_the_field_a_command_opens(self):
        h = self._editor("ax", text='key cmd+s ; type "Report" ; key return')
        h.fake("_fake.config", {"slow_panel_ms": 500})
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say("save this as Report")
        self.assertTrue(h.wait_done(r["task_id"], timeout=20)["ok"])
        self.assertTrue(h.world()["saved_to"].endswith("/Report"), h.world()["saved_to"])

    def test_typing_is_held_when_no_field_ever_takes_the_keyboard(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks('press %d ; type "zzz" ; key return' % find(body, "Sort by Name"))
            return chunks('done "ok"')
        self.h = h = Harness(rule, type_focus_wait_ms=300)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("sort the files by name")
        h.wait_done(r["task_id"], timeout=20)
        sent = self._sent(h)
        self.assertNotIn("type", sent)
        self.assertNotIn("key:return", sent)
        self.assertIn("Nothing was typed", last_user_text(h.model.requests[1]["body"]))

    def test_the_planners_own_words_come_back_to_it(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks("The version shown here is 26.5.2.\nactivate Editor")
            return chunks('done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("note the version in the editor")
        h.wait_done(r["task_id"], timeout=20)
        self.assertIn("The version shown here is 26.5.2.", last_user_text(h.model.requests[1]["body"]))


class SelectText(unittest.TestCase):
    """`select "text"`: the planner names the text, the helper finds it."""

    DOC = "Launch notes\nThe colour is final.\nColour tokens come next."

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, first, goal="make the title bold"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(first if n == 1 else 'done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"editor_text": self.DOC})
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say(goal)
        return h, h.wait_done(r["task_id"], timeout=20)

    def test_spellings(self):
        ok = lambda line: parse_command_line(line)
        self.assertEqual(ok('select "Launch notes"'), [{"do": "select", "text": "Launch notes"}])
        self.assertEqual(ok('select 3 "Launch notes"'), [{"do": "select", "target": 3, "text": "Launch notes"}])
        self.assertEqual(ok('highlight "a b" ; key cmd+b')[0], {"do": "select", "text": "a b"})
        for prose in ("select all", "Select the title first", 'select ""', "select 3"):
            with self.assertRaises(InvalidAction, msg=prose):
                ok(prose)
        self.assertIn("select needs the exact text", why_not_a_command("select the title"))
        self.assertIn('select "the exact text"', why_not_a_command("click 1 1 1 100"))

    def test_select_then_format_in_one_reply(self):
        h, done = self._run('select "Launch notes" ; key cmd+b')
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertEqual(w["bold"], ["Launch notes"])
        self.assertEqual(w["editor_text"], self.DOC)                  # nothing was typed over
        self.assertEqual([e for e in h.events if e.get("event") == "review"], [])
        self.assertIn('[selected text: "Launch notes"]', last_user_text(h.model.requests[1]["body"]))

    def test_select_then_type_replaces_only_that_text(self):
        h, done = self._run('select "The colour is final." ; type "Colours are settled."', "fix that sentence")
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["editor_text"], "Launch notes\nColours are settled.\nColour tokens come next.")

    def test_text_that_is_not_there_selects_nothing_and_says_so(self):
        h, _ = self._run('select "Launch plan" ; key cmd+b')
        w = h.world()
        self.assertEqual((w["selection"], w["bold"]), (None, []))
        self.assertIn("that text is not in the field", last_user_text(h.model.requests[1]["body"]))

    def test_text_that_is_there_twice_selects_nothing_and_says_so(self):
        h, _ = self._run('select "olour" ; key delete', "tidy the spelling")
        w = h.world()
        self.assertEqual((w["selection"], w["editor_text"]), (None, self.DOC))
        self.assertIn("there 2 times", last_user_text(h.model.requests[1]["body"]))

    def test_the_same_unreadable_reply_twice_is_named_as_a_repeat(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks("click 1 1 1 100" if n <= 2 else 'done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say("make the title bold")
        h.wait_done(r["task_id"], timeout=20)
        second, third = (last_user_text(h.model.requests[i]["body"]) for i in (1, 2))
        self.assertIn("takes an element's number or its name", second)
        self.assertNotIn("You sent exactly that before", second)
        self.assertIn("You sent exactly that before", third)


class Renaming(unittest.TestCase):
    """A name being edited in place, as Finder does after New Folder with
    Selection: the field with the keyboard is not part of the row."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, say="put the notes in a folder called Receipts"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say(say)
        return h, h.wait_done(r["task_id"], timeout=20)

    NEW = staticmethod(lambda b: 'press %d ; menu "File > New Folder with Selection"' % find(b, "notes.txt"))

    @staticmethod
    def _field(body):
        import re
        return int(re.search(r"^(\d+) textfield =New Folder With Items", last_user_text(body), re.M).group(1))

    def _after_menu(self, h):
        log = h.input_log()
        at = next(i for i, x in enumerate(log) if x["method"] == "menu_press")
        return [x["method"] for x in log[at + 1:]]

    def test_the_field_with_the_keyboard_is_shown_to_the_planner(self):
        h, done = self._run([self.NEW, 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn("=New Folder With Items", text)
        self.assertIn("has the keyboard", text)
        self.assertIn('[selected text: "New Folder With Items"]', text)

    def test_typing_at_the_row_goes_into_the_name_being_edited(self):
        h, done = self._run([self.NEW, lambda b: 'type %d "Receipts" ; key return' % find(b, "Folder"), 'done "ok"'])
        self.assertTrue(done["ok"], done)
        w = h.world()
        self.assertIn("Receipts", w["files"])
        self.assertEqual(w["folders"], {"Receipts": ["notes.txt"]})
        self.assertEqual(self._after_menu(h), ["ax_focus", "key", "type", "key"])   # the row is never pressed

    def test_typing_at_the_field_by_number(self):
        h, done = self._run([self.NEW, lambda b: 'type %d "Receipts" ; key return' % self._field(b), 'done "ok"'])
        self.assertEqual(h.world()["folders"], {"Receipts": ["notes.txt"]})
        self.assertNotIn("ax_set_value", self._after_menu(h))   # at the keyboard, as a person renames

    def test_the_whole_thing_in_one_reply(self):
        h, done = self._run([lambda b: self.NEW(b) + ' ; type "Receipts" ; key return', 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["folders"], {"Receipts": ["notes.txt"]})
        self.assertEqual(len(h.model.requests), 2)

    def test_typing_at_a_plain_row_types_nothing_and_says_how_to_rename(self):
        h, done = self._run([lambda b: 'type %d "Receipts"' % find(b, "notes.txt"), 'done "ok"'], "rename the notes")
        self.assertNotIn("type", [x["method"] for x in h.input_log()])
        self.assertNotIn("ax_press", [x["method"] for x in h.input_log()])
        note = last_user_text(h.model.requests[1]["body"])
        self.assertIn("is a row, not a text field", note)
        self.assertIn("key return", note)


class Changes(unittest.TestCase):
    """The planner is told what is different from the look it last saw."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    @staticmethod
    def _items(app="Files", window="Documents", names=(), values=None, cut=False):
        d = {}
        for k in names:
            d[k] = d.get(k, 0) + 1
        return {"app": app, "window": window, "names": d, "values": values or {}, "cut": cut}

    def test_appeared_and_gone(self):
        from pilot.observe import changes_between
        a = self._items(names=[("row", "a.pdf"), ("row", "b.pdf"), ("button", "Share")])
        b = self._items(names=[("row", "Receipts"), ("button", "Share")])
        self.assertEqual(changes_between(a, b), ['Appeared: row "Receipts".', 'Gone: row "a.pdf", row "b.pdf".'])
        self.assertEqual(changes_between(a, a), [])
        self.assertEqual(changes_between(None, b), [])

    def test_a_step_that_did_nothing_is_said_plainly(self):
        from pilot.observe import changes_between, NOTHING_CHANGED
        a = dict(self._items(names=[("row", "a.pdf")]), sig="s1")
        same = dict(self._items(names=[("row", "a.pdf")]), sig="s1")
        focus_moved = dict(self._items(names=[("row", "a.pdf")]), sig="s2")
        self.assertEqual(changes_between(a, same), [NOTHING_CHANGED])
        self.assertEqual(changes_between(a, focus_moved), [])      # something moved that has no name: say nothing
        cut_a, cut_b = dict(a, cut=True), dict(same, cut=True)
        self.assertEqual(changes_between(cut_a, cut_b), [NOTHING_CHANGED])
        self.assertEqual(changes_between(cut_a, dict(focus_moved, cut=True)), [])

    def test_a_long_task_is_reminded_how_long_it_has_been(self):
        def rule(body, idx, srv):
            return chunks('key down')
        self.h = h = Harness(rule, nudge_after_steps=2, max_steps=4)
        h.pilot.say("look through this list slowly for me")
        deadline = time.time() + 15
        while len(h.model.requests) < 3 and time.time() < deadline:
            time.sleep(0.05)
        texts = [last_user_text(q["body"]) for q in h.model.requests]
        self.assertGreaterEqual(len(texts), 3)
        self.assertNotIn("You have taken", texts[0])
        self.assertTrue(any("You have taken 2 steps" in t or "You have taken 3 steps" in t for t in texts), texts[-1][-400:])

    def test_a_second_copy_of_a_name_counts(self):
        from pilot.observe import changes_between
        a = self._items(names=[("row", "Untitled")])
        b = self._items(names=[("row", "Untitled"), ("row", "Untitled")])
        self.assertEqual(changes_between(a, b), ['Appeared: row "Untitled".'])

    def test_a_field_that_holds_something_new(self):
        from pilot.observe import changes_between
        k = ("textfield", "Save As")
        a = self._items(names=[k], values={k: "Untitled"})
        b = self._items(names=[k], values={k: "Lunch"})
        self.assertEqual(changes_between(a, b), ['textfield "Save As" now holds "Lunch" (it held "Untitled").'])

    def test_another_app_or_window_is_said_not_listed(self):
        from pilot.observe import changes_between
        a = self._items(names=[("row", "a.pdf")])
        self.assertEqual(changes_between(a, self._items(app="Editor", names=[("button", "Save")])),
                         ["In front now: Editor (it was Files)."])
        out = changes_between(a, self._items(window="Receipts", names=[("row", "a.pdf"), ("row", "b.pdf")]))
        self.assertEqual(out, ['The window is now "Receipts" (it was "Documents").', 'Appeared: row "b.pdf".'])

    def test_a_list_cut_short_is_not_compared(self):
        from pilot.observe import changes_between
        a = self._items(names=[("row", "a.pdf"), ("row", "b.pdf")], cut=True)
        self.assertEqual(changes_between(a, self._items(names=[("row", "a.pdf")])), [])

    def test_long_lists_are_summed_up(self):
        from pilot.observe import changes_between
        a = self._items(names=[("row", "f%d" % i) for i in range(10)])
        out = changes_between(a, self._items())
        self.assertEqual(len(out), 1)
        self.assertTrue(out[0].endswith("and 4 more."), out)

    def test_the_planner_is_shown_what_its_step_did(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks('press %d ; menu "File > New Folder with Selection" ; type "Receipts" ; key return' % find(body, "notes.txt"))
            return chunks('done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("put the notes in a folder called Receipts")
        h.wait_done(r["task_id"], timeout=20)
        first, second = last_user_text(h.model.requests[0]["body"]), last_user_text(h.model.requests[1]["body"])
        self.assertNotIn("What changed since your last reply", first)
        self.assertIn("What changed since your last reply", second)
        self.assertIn('Appeared: row "Receipts', second)
        self.assertIn('Gone: row "notes.txt', second)


class BySight(unittest.TestCase):
    """A name the element list does not have is looked for on the screen by
    the local screen-pointing model, when one is configured."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, sight_reply, sight=True):
        from pilot.model import ModelClient
        seen = {"sight": 0}

        def rule(body, idx, srv):
            if has_image(body):
                seen["sight"] += 1
                return chunks(sight_reply)
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        if sight:
            h.pilot.cfg.sight_family = "holo2"
            h.pilot.sight = ModelClient(h.pilot.planner.url, "screen-model", None, 10.0, 15.0, 96)
        r = h.pilot.say("sort these out for me please, thanks")
        return h, h.wait_done(r["task_id"], timeout=20), seen

    def _centre_of(self, h, label):
        snap = h.deskd.call("ax_snapshot", {"scope": "focused_window", "interactive_only": False, "max_nodes": 700})
        el = next(e for e in snap["elements"] if label in (e.get("title"), e.get("description"), e.get("value")))
        f = el["frame"]
        return (f[0] + f[2] / 2.0) / 1000.0 * 1000, (f[1] + f[3] / 2.0) / 800.0 * 1000

    def test_a_thing_with_no_entry_is_found_by_looking(self):
        h0 = Harness(lambda body, idx, srv: chunks('done "x"'))
        try:
            h0.fake("_fake.front", {"app": "Files"})
            nx, ny = self._centre_of(h0, "Sort by Size")
        finally:
            h0.close()
        h, done, seen = self._run(['click "the control that puts the biggest first"', 'done "ok"'],
                                  '{"x": %d, "y": %d}' % (round(nx), round(ny)))
        self.assertTrue(done["ok"], done)
        self.assertEqual(seen["sight"], 1)
        self.assertEqual(h.world()["sort"], "size")
        rows = [x for x in h.pilot.journal.history(done["task_id"]) if x.get("kind") == "sight"]
        self.assertTrue(rows and rows[0].get("found"), rows)
        self.assertIn("found by looking at the screen", last_user_text(h.model.requests[-1]["body"]))

    def test_a_name_in_the_list_never_asks_the_screen_model(self):
        h, done, seen = self._run(['press "Sort by Size"', 'done "ok"'], '{"x": 1, "y": 1}')
        self.assertEqual(seen["sight"], 0)
        self.assertEqual(h.world()["sort"], "size")

    def test_when_it_cannot_be_seen_either_nothing_is_clicked(self):
        h, done, seen = self._run(['click "the purple unicorn"', 'done "gave up"'], "I cannot find that.")
        self.assertEqual(seen["sight"], 1)
        self.assertEqual(h.world()["sort"], "none")
        self.assertIn('nothing on the screen is named "the purple unicorn"', last_user_text(h.model.requests[-1]["body"]))

    def test_without_a_screen_model_a_missing_name_is_just_missing(self):
        h, done, seen = self._run(['click "the purple unicorn"', 'done "gave up"'], '{"x": 500, "y": 500}', sight=False)
        self.assertEqual(seen["sight"], 0)


class AfterANo(unittest.TestCase):
    """A declined step is not done and not asked for twice; the task may go on another way."""

    SEL = staticmethod(lambda b: "click %d" % find(b, "notes.txt"))
    TRASH = staticmethod(lambda b: "press %d" % find(b, "Move to Trash"))

    def tearDown(self):
        if getattr(self, "h", None):
            self.h.close()

    def _run(self, replies, say, decide=None):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        r = h.pilot.say(say)
        if decide:
            h.wait_event(lambda e: e["event"] == "review")
            h.pilot.decide(decide)
        return h, h.wait_done(r["task_id"], timeout=15)

    def test_the_task_goes_on_another_way_and_says_what_was_refused(self):
        h, done = self._run([self.SEL, self.TRASH, 'done "Left it where it was."'], "get rid of notes.txt",
                            decide="deny")
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["trash"], [])
        self.assertEqual(len(done["declined"]), 1)
        self.assertIn("Declined and not done", done["summary"])
        self.assertEqual(len([e for e in h.events if e["event"] == "review"]), 1)

    def test_the_same_step_is_never_put_to_the_person_twice(self):
        h, done = self._run([self.SEL, self.TRASH, self.TRASH, self.TRASH], "get rid of notes.txt", decide="deny")
        self.assertFalse(done["ok"])
        self.assertEqual(h.world()["trash"], [])
        self.assertEqual(len([e for e in h.events if e["event"] == "review"]), 1)

    def test_sent_once_more_it_is_refused_unasked_and_the_task_gets_one_more_reply(self):
        h, done = self._run([self.SEL, self.TRASH, self.TRASH, 'done "Left it where it was."'],
                            "get rid of notes.txt", decide="deny")
        self.assertTrue(done["ok"], done)                                # one slip does not end the task
        self.assertEqual(h.world()["trash"], [])
        self.assertEqual(len([e for e in h.events if e["event"] == "review"]), 1)   # the person is asked once
        self.assertIn("The person said no to it and it will never run",
                      last_user_text(h.model.requests[3]["body"]))

    def test_a_no_to_a_button_is_a_no_to_the_key_that_presses_it(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['press "Send"', "key return", "key space", 'done "Not sent."'][min(n, 4) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Mail"})
        r = h.pilot.say("send it")
        h.wait_event(lambda e: e["event"] == "review")
        h.pilot.decide("deny")
        done = h.wait_done(r["task_id"], timeout=15)
        self.assertEqual([e["method"] for e in h.input_log() if e["method"] in ("key", "ax_press", "click")], [])
        self.assertEqual(len([e for e in h.events if e["event"] == "review"]), 1)      # asked once, never again
        self.assertFalse(done["ok"])                                                   # the second try ends it
        self.assertIn("by any other that does the same thing", last_user_text(h.model.requests[2]["body"]))

    def test_what_counts_as_the_declined_control(self):
        from pilot.actions import ground
        from pilot.loop import _ctl_key, _reaches_declined
        from pilot.tests.test_units import el, obs

        def reaches(line, els):
            ob = obs(els, app="Mail")
            act = validate(parse_reply(line)[1][0], ob)
            send = next(c for c in ob.candidates if c.label == "Send")
            return _reaches_declined({_ctl_key(send)}, act, ground(act, ob), ob)
        send, other = el(1, "AXButton", "Send"), el(2, "AXButton", "Save Draft")
        field = el(3, "AXTextField", desc="Subject", actions=(), focused=True)
        area = el(4, "AXTextArea", desc="Message body", actions=(), focused=True)
        self.assertTrue(reaches("press 1", [send, other]))                 # the control itself, whatever its number
        self.assertTrue(reaches("click 2", [other, send]))
        self.assertFalse(reaches("press 2", [send, other]))                # another control
        self.assertTrue(reaches("key return", [send, other]))              # the key that presses the button in front
        self.assertTrue(reaches("key space", [send, other]))
        self.assertTrue(reaches("key return", [send, field]))              # Return in a one-line field commits
        self.assertFalse(reaches("key return", [send, area]))              # Return in a text area is a new line
        self.assertFalse(reaches("key cmd+a", [send, other]))
        self.assertFalse(reaches('type "hello"', [send, area]))
        self.assertFalse(_reaches_declined(set(), validate(parse_reply("key return")[1][0], obs([send])), None, obs([send])))

    def test_after_a_no_nothing_risky_runs_on_a_countdown(self):
        # a different risky step after the no: it would have run by itself when its
        # countdown ended; now it waits for a yes, gets none, and the task ends
        h, done = self._run([self.SEL, self.TRASH, "key cmd+delete", 'done "ok"'], "get rid of notes.txt",
                            decide="deny")
        cards = [e for e in h.events if e["event"] == "review"]
        self.assertEqual([c["risk"] for c in cards], ["medium", "high"])
        self.assertIn("declined earlier", cards[1].get("detail") or "")
        self.assertFalse(done["ok"])
        self.assertEqual(h.world()["trash"], [])
        self.assertEqual(len(done["declined"]), 2)


class NamesAndFiles(unittest.TestCase):
    def tearDown(self):
        if getattr(self, "h", None):
            self.h.close()

    @staticmethod
    def _ob(els, app="Files", window=None):
        from pilot.observe import Candidate, Observation
        ob = Observation()
        ob.app = {"name": app}
        ob.window = window or {"title": "Bench"}
        ob.candidates = [Candidate(i + 1, e) for i, e in enumerate(els)]
        ob.by_idx = {c.idx: c for c in ob.candidates}
        return ob

    def test_a_sidebar_entry_and_a_file_row_with_one_name_are_two_things(self):
        from pilot.observe import find_named
        side = {"id": "s", "role": "AXRow", "title": "Downloads", "frame": [0, 100, 150, 20]}
        row = {"id": "r", "role": "AXRow", "title": "Downloads | 0 | Today at 6:32 AM | --", "frame": [200, 100, 500, 20]}
        other = {"id": "o", "role": "AXRow", "title": "Downloads backup | 4 | Yesterday | --", "frame": [200, 130, 500, 20]}
        ob = self._ob([side, row, other])
        c, same = find_named(ob, "Downloads")
        self.assertIsNone(c)
        self.assertEqual(sorted(x.idx for x in same), [1, 2])
        # alone, the file row is still found by the name in its first column
        c, same = find_named(self._ob([row, other]), "Downloads")
        self.assertEqual(c.idx, 1)

    def test_open_takes_the_name_of_a_file_on_screen(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks('open "report.pdf"' if n == 1 else 'done "ok"')
        self.h = h = Harness(rule)
        r = h.pilot.say("open the report")
        done = h.wait_done(r["task_id"], timeout=15)
        steps = [e for e in h.events if e["event"] == "step"]
        self.assertEqual(steps[0]["action"]["do"], "double_click")
        self.assertTrue(steps[0]["ok"], steps[0])
        self.assertIn("report.pdf", json.dumps(steps[0]))

    def test_open_still_means_an_app_first(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks('open "Editor"' if n == 1 else 'done "ok"')
        self.h = h = Harness(rule)
        r = h.pilot.say("open the editor")
        h.wait_done(r["task_id"], timeout=15)
        steps = [e for e in h.events if e["event"] == "step"]
        self.assertIn(steps[0]["action"]["do"], ("open", "activate"))

    def test_typing_at_a_prompt_nobody_asked_for(self):
        from pilot.actions import Action
        from pilot.loop import terminal_unasked
        area = {"id": "t", "role": "AXTextArea", "description": "shell", "frame": [0, 0, 600, 400], "focused": True}
        term = self._ob([area], app="Terminal", window={"title": "zsh"})
        page = {"id": "t", "role": "AXTextArea", "description": "text", "frame": [0, 0, 600, 400], "focused": True}
        doc = self._ob([page], app="Editor", window={"title": "Untitled"})
        typed = Action("type")
        typed.text = "md5 *"
        keyed = Action("key")
        keyed.combo = "cmd+k"
        self.assertTrue(terminal_unasked(typed, term, "find the duplicate photos"))
        self.assertFalse(terminal_unasked(typed, term, "run ls in the terminal"))
        self.assertFalse(terminal_unasked(typed, doc, "find the duplicate photos"))
        self.assertFalse(terminal_unasked(keyed, term, "tidy up"))


class Formatting(unittest.TestCase):
    """What is bold, italic or larger in a text area is shown, and a change to it is a change."""

    @staticmethod
    def _ob(styles, value="Kitchen rota\nEach team takes the kitchen for a week."):
        from pilot.observe import Candidate, Observation, signature_of
        el = {"id": "t", "role": "AXTextArea", "description": "text", "value": value, "frame": [0, 0, 600, 400]}
        if styles is not None:
            el["styles"] = styles
        ob = Observation()
        ob.app = {"name": "Editor"}
        ob.window = {"title": "Untitled"}
        ob.candidates = [Candidate(1, el, long_value=True)]
        ob.by_idx = {1: ob.candidates[0]}
        ob.signature = signature_of({"app": ob.app, "window": ob.window, "elements": [el]})
        return ob

    def test_the_planner_is_told_what_is_bold(self):
        from pilot.observe import formatting_of
        ob = self._ob([{"at": 0, "text": "Kitchen rota", "bold": True},
                       {"at": 40, "text": "a week", "italic": True, "underline": True},
                       {"at": 60, "text": "Title", "size": 18}])
        line = formatting_of(ob.candidates[0])
        self.assertEqual(line, 'formatting: bold: "Kitchen rota"; italic underline: "a week"; 18 pt: "Title". '
                               "The rest is plain.")
        self.assertIn("    " + line, ob.to_text([], False))
        self.assertEqual(formatting_of(self._ob([]).candidates[0]), "formatting: none, all of it is plain text")
        self.assertEqual(formatting_of(self._ob(None).candidates[0]), "")     # the helper could not read it
        self.assertNotIn("formatting", self._ob(None).to_text([], False))

    def test_a_change_of_formatting_alone_is_a_change(self):
        from pilot.observe import NOTHING_CHANGED, changes_between, items_of
        plain, bold = self._ob([]), self._ob([{"at": 0, "text": "Kitchen rota", "bold": True}])
        self.assertNotEqual(plain.signature, bold.signature)
        said = changes_between(items_of(plain), items_of(bold))
        self.assertEqual(said, ['The text\'s formatting: bold: "Kitchen rota". The rest is plain.'])
        self.assertEqual(changes_between(items_of(bold), items_of(self._ob([{"at": 0, "text": "Kitchen rota", "bold": True}]))),
                         [NOTHING_CHANGED])


class SettingsWindows(unittest.TestCase):
    """A document that happens to be called "Security" is not a settings pane."""

    @staticmethod
    def _rate(app, window, el, raw):
        from pilot.actions import ground, validate
        from pilot.observe import Candidate, Observation
        from pilot.risk import classify
        ob = Observation()
        ob.app = {"name": app}
        ob.window = window
        ob.candidates = [Candidate(1, el)]
        ob.by_idx = {1: ob.candidates[0]}
        a = validate(raw, ob)
        return classify(a, ground(a, ob).cand, ob).tier

    def test_a_document_title_is_not_a_settings_window(self):
        box = {"id": "b", "role": "AXCheckBox", "title": "Wrap to Page", "frame": [10, 10, 80, 22], "actions": ["AXPress"]}
        item = {"id": "m", "role": "AXMenuItem", "title": "Memo - Kitchen.rtf", "frame": [10, 10, 80, 22], "actions": ["AXPress"]}
        doc = {"title": "Memo - Security.rtf", "document": "file:///Users/sam/Memo%20-%20Security.rtf"}
        self.assertEqual(self._rate("Editor", doc, item, {"do": "press", "target": 1}), "low")
        self.assertEqual(self._rate("Editor", {"title": "Security options.txt"}, box, {"do": "press", "target": 1}), "low")
        # a real settings window still pauses
        self.assertEqual(self._rate("Editor", {"title": "Privacy & Security"}, box, {"do": "press", "target": 1}), "medium")
        self.assertEqual(self._rate("System Settings", {"title": "Displays"}, box, {"do": "press", "target": 1}), "medium")


class KeptText(unittest.TestCase):
    """What one window showed stays with the planner when another is in front."""

    @staticmethod
    def _look(app, title, text, secure=False):
        from pilot.observe import Candidate, Observation
        ob = Observation()
        ob.app = {"name": app}
        ob.window = {"title": title}
        el = {"id": "t", "role": "AXSecureTextField" if secure else "AXTextArea", "title": "", "value": text,
              "frame": [0, 0, 400, 300], "actions": [], "enabled": True}
        ob.candidates = [Candidate(1, el, long_value=True)]
        return ob

    def test_panels_and_folder_windows_are_not_reading_matter(self):
        import collections, tempfile
        from pilot.observe import Candidate
        from pilot.loop import _keep_text
        seen = collections.OrderedDict()
        page = "Price list\n" + "\n".join("Item %d | 9.99" % i for i in range(30))
        _keep_text(seen, self._look("Browser", "Prices", page))
        # a Save panel: a Cancel button, a Save button and a name field, over a long list of places
        panel = self._look("Sheets", "Save", "Favorites\nApplications\nDocuments\nDesktop\n" * 20)
        for i, (role, title) in enumerate((("AXButton", "Cancel"), ("AXButton", "Save"), ("AXTextField", "Save As:")), 2):
            panel.candidates.append(Candidate(i, {"id": "p%d" % i, "role": role, "title": title, "value": "",
                                                  "frame": [0, 0, 80, 20], "actions": ["AXPress"], "enabled": True}))
        kept = _keep_text(seen, panel)
        self.assertEqual([w for w, _ in kept], ["Browser: Prices"])
        self.assertNotIn("Sheets: Save", seen)
        # a window on a folder: its listing is a place, and stale as soon as a file is saved
        with tempfile.TemporaryDirectory() as d:
            folder = self._look("Files", "Bench", "report.pdf | Today\n" * 30)
            folder.window["document"] = d
            _keep_text(seen, folder)
        self.assertEqual(list(seen), ["Browser: Prices"])
        # a page that lists a thing twice is kept once
        twice = self._look("Browser", "Twice", "\n".join(["Standing desk | 489.00", "Office chair | 342.00"] * 2 + ["x" * 20]))
        _keep_text(seen, twice)
        self.assertEqual(seen["Browser: Twice"].count("Standing desk | 489.00"), 1)

    def test_a_short_document_is_kept_too(self):
        import collections, tempfile
        from pilot.observe import Candidate
        from pilot.loop import _keep_text
        def page(app, title, text, doc=None):
            ob = self._look(app, title, "")
            ob.window = {"title": title}
            if doc:
                ob.window["document"] = doc
            ob.candidates = [Candidate(1, {"id": "s", "role": "AXStaticText", "title": "", "value": text,
                                           "frame": [0, 0, 400, 300], "actions": [], "enabled": False})]
            return ob
        seen = collections.OrderedDict()
        with tempfile.NamedTemporaryFile(suffix=".pdf") as f:
            _keep_text(seen, page("Viewer", "INV-7.pdf", "Invoice INV-7\nDate: 2031-04-02\nAmount due: $925.50", f.name))
            kept = _keep_text(seen, page("Files", "Elsewhere", "Name"))
        self.assertEqual([w for w, _ in kept], ["Viewer: INV-7.pdf"])
        self.assertIn("925.50", kept[0][1])
        # the same few words in a window that is not on a file are chrome, as before
        seen = collections.OrderedDict()
        _keep_text(seen, page("Settings", "General", "About\nSoftware Update\nStorage"))
        self.assertEqual(_keep_text(seen, page("Files", "Elsewhere", "Name")), [])

    def test_other_windows_text_is_carried(self):
        import collections
        from pilot.loop import _keep_text
        seen = collections.OrderedDict()
        self.assertEqual(_keep_text(seen, self._look("Editor", "Kitchen.rtf", "Kitchen memo\n15 January\nBring mugs back.")), [])
        kept = _keep_text(seen, self._look("Editor", "Parking.rtf", "Parking memo\n2 March\nBay 4 is closed."))
        self.assertEqual([k for k, _ in kept], ["Editor: Kitchen.rtf"])
        self.assertIn("Bring mugs back.", kept[0][1])
        kept = _keep_text(seen, self._look("Editor", "Untitled", ""))
        self.assertEqual([k for k, _ in kept], ["Editor: Kitchen.rtf", "Editor: Parking.rtf"])
        text = self._look("Editor", "Untitled", "").to_text([], show_apps=False, kept=kept)
        self.assertIn("Text you saw earlier in this task in other windows", text)
        self.assertIn("    Bay 4 is closed.", text)
        # back in a window it has seen: that one is on screen, so it is not repeated
        kept = _keep_text(seen, self._look("Editor", "Kitchen.rtf", "Kitchen memo\n15 January\nBring mugs back, please."))
        self.assertEqual([k for k, _ in kept], ["Editor: Parking.rtf"])
        self.assertTrue(seen["Editor: Kitchen.rtf"].endswith("please."))

    def test_bounds(self):
        import collections
        from pilot.loop import _keep_text, KEPT_DOCS, KEPT_CHARS, KEPT_TOTAL
        seen = collections.OrderedDict()
        for i in range(KEPT_DOCS + 3):
            _keep_text(seen, self._look("Editor", "doc %d" % i, "x" * 4000))
        self.assertEqual(len(seen), KEPT_DOCS)
        kept = _keep_text(seen, self._look("Editor", "other", "short"))
        self.assertTrue(all(len(t) <= KEPT_CHARS for _, t in kept))
        self.assertLessEqual(sum(len(t) for _, t in kept), KEPT_TOTAL)


class Notebook(unittest.TestCase):
    """What a verified task taught is recalled for the next one like it."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_a_verdict_teaches_and_the_next_task_is_reminded(self):
        from pilot.loop import PilotError
        replies = ['press "Sort by Size"', 'done "sorted"', 'done "ok"']

        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("put the biggest files at the top of this list for me")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertNotIn("From earlier tasks on this Mac", last_user_text(h.model.requests[0]["body"]))
        out = h.pilot.verdict(r["task_id"], True)
        self.assertTrue(out.get("verified"), out)
        self.assertGreaterEqual(out.get("learnt", 0), 1, out)
        with self.assertRaises(PilotError):
            h.pilot.verdict("no-such-task", True)
        with self.assertRaises(PilotError):
            h.pilot.verdict(r["task_id"], "yes")
        # the same kind of request again: the note comes back as a hint, once
        r2 = h.pilot.say("put the biggest files at the top of the list")
        h.wait_done(r2["task_id"], timeout=20)
        text = last_user_text(h.model.requests[2]["body"])
        self.assertIn("From earlier tasks on this Mac", text)
        self.assertIn("Sort by Size", text)

    def test_an_unverified_done_teaches_no_recipe(self):
        replies = ['press "Sort by Size"', 'done "sorted"']

        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(replies[min(n, len(replies)) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("put the biggest files at the top of this list for me")
        h.wait_done(r["task_id"], timeout=20)
        deadline = time.time() + 5
        rows = []
        while time.time() < deadline:
            rows = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "learned"]
            if rows:
                break
            time.sleep(0.05)
        self.assertTrue(rows, "the task was never looked at for notes")
        self.assertFalse(rows[-1].get("verified"))
        self.assertEqual([n for n in h.pilot.notebook.notes() if n.kind == "recipe"], [])

    def test_the_notebook_can_be_switched_off(self):
        from pilot.config import Config
        self.assertTrue(Config().notebook)


class ByName(unittest.TestCase):
    """An element can be given by its name; it is found on the screen as it
    is when the command runs."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, front="Files", say="sort these out for me please, thanks"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": front})
        r = h.pilot.say(say)
        return h, h.wait_done(r["task_id"], timeout=20)

    def test_parsing(self):
        self.assertEqual(parse_reply('press "Save"')[1], [{"do": "press", "name": "Save"}])
        self.assertEqual(parse_reply('press button "Add Tags"')[1], [{"do": "press", "name": "Add Tags", "role": "button"}])
        self.assertEqual(parse_reply('click "notes.txt" cmd')[1],
                         [{"do": "click", "name": "notes.txt", "modifiers": ["cmd"]}])
        self.assertEqual(parse_reply('dclick row "Reports"')[1], [{"do": "double_click", "name": "Reports", "role": "row"}])
        self.assertEqual(parse_reply('rclick menu item "Copy"')[1],
                         [{"do": "right_click", "name": "Copy", "role": "menuitem"}])
        self.assertEqual(parse_reply('type "Subject" "Hello"')[1], [{"do": "type", "name": "Subject", "text": "Hello"}])
        self.assertEqual(parse_reply('press 14')[1], [{"do": "press", "target": 14}])
        # the form the action history prints, which planners copy back
        self.assertEqual(parse_reply('press [13] "4" ; press [10] "Multiply"')[1],
                         [{"do": "press", "name": "4", "num": 13}, {"do": "press", "name": "Multiply", "num": 10}])
        self.assertEqual(parse_reply('press [13]')[1], [{"do": "press", "target": 13}])
        self.assertEqual(parse_reply('press [13] "4"')[1], [{"do": "press", "name": "4", "num": 13}])
        self.assertEqual(parse_reply('press 64 "Bench"')[1], [{"do": "press", "name": "Bench", "num": 64}])
        self.assertEqual(parse_reply('click 31 "holiday.jpg" cmd')[1],
                         [{"do": "click", "modifiers": ["cmd"], "name": "holiday.jpg", "num": 31}])
        self.assertEqual(parse_reply('type [24] "Search" "trackpad"')[1],
                         [{"do": "type", "name": "Search", "text": "trackpad", "num": 24}])
        self.assertEqual(parse_reply('type 24 "Search" "trackpad"')[1],
                         [{"do": "type", "name": "Search", "text": "trackpad", "num": 24}])
        self.assertEqual(parse_reply('type [24] "hello"')[1], [{"do": "type", "target": 24, "text": "hello"}])
        self.assertEqual(parse_reply('type 24 "hello"')[1], [{"do": "type", "target": 24, "text": "hello"}])
        for bad in ('press ""', 'press the big "Save" button now', 'press "Save" "Cancel"'):
            with self.assertRaises(InvalidAction):
                parse_reply(bad)

    def test_press_by_name(self):
        h, done = self._run(['press "Sort by Size"', 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["sort"], "size")

    def test_a_number_written_with_the_name_settles_what_the_name_cannot(self):
        # a name nothing has, with the number of a real element from the look the planner read
        h, done = self._run([lambda body: 'press %d "the size sorter"' % find(body, "Sort by Size"), 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["sort"], "size")

    def test_a_row_by_the_start_of_its_name(self):
        h, done = self._run(['press "notes.txt"', 'done "ok"'])
        self.assertEqual(h.world()["selected"], "notes.txt")

    def test_a_name_that_only_appears_after_the_command_before_it(self):
        # Cancel is not on the screen the planner saw: Save puts the panel up
        h, done = self._run(['press "Save" ; press "Cancel"', 'done "ok"'], front="Editor")
        self.assertTrue(done["ok"], done)
        self.assertIsNone(h.world()["panel"])
        self.assertEqual(len(h.model.requests), 2)

    def test_typing_into_a_field_by_name(self):
        h, done = self._run(['type "Subject" "Hello" ; type "To" "sam@example.com"', 'done "ok"'], front="Mail")
        self.assertEqual(h.world()["mail"]["subject"], "Hello")
        self.assertEqual(h.world()["mail"]["to"], "sam@example.com")

    def test_no_such_name_says_so_and_runs_nothing(self):
        h, done = self._run(['press "Frobnicate"', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn('nothing on the screen is named "Frobnicate"', text)
        log = h.fake("_fake.log")
        log = log.get("log", log) if isinstance(log, dict) else log
        self.assertEqual([e for e in log if e.get("method") in ("ax_press", "click")], [])

    def test_a_shared_name_asks_for_the_number(self):
        h, done = self._run(['press "Sort by"', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn('2 elements are named "Sort by"', text)
        self.assertEqual(h.world()["sort"], "none")

    def test_a_named_send_still_stops_for_review(self):
        # mid-reply the send is held back; proposed again it raises a card nobody answers
        h, done = self._run(['type "Subject" "Hi" ; press "Send"', 'press "Send"', 'done "ok"'], front="Mail",
                            say="send sam a note that says hi")
        cards = [e for e in h.events if e.get("event") == "review"]
        self.assertEqual([c.get("risk") for c in cards], ["high"])
        self.assertIn("Send", cards[0].get("title") or "")
        self.assertFalse(h.world()["mail"]["sent"])
        # the task may finish another way, but it says what was refused
        self.assertEqual(len(done["declined"]), 1)
        self.assertIn("Send", done["declined"][0])
        self.assertIn("Declined and not done", done["summary"])

    def test_leaked_tool_call_wrappers_are_read_as_the_command_inside(self):
        say, acts = parse_reply('Opening it.<tool_call>\n<function=open "Notes"<tool_call>\n<function=wait "1000"<tool_call>')
        self.assertEqual(acts, [{"do": "open", "app": "Notes"}])
        self.assertEqual(parse_reply('<function=press "Save"></function>')[1], [{"do": "press", "name": "Save"}])
        self.assertEqual(parse_reply('type "a < b"')[1], [{"do": "type", "text": "a < b"}])
        self.assertEqual(parse_reply('type "<function=x>"')[1], [{"do": "type", "text": "<function=x>"}])
        self.assertEqual(parse_reply('type "see <tool_call> here"')[1][0]["text"], "see <tool_call> here")

    def test_a_reply_longer_than_the_limit_runs_its_first_commands(self):
        from pilot.actions import MAX_COMMANDS_PER_REPLY
        line = " ; ".join(["key down"] * (MAX_COMMANDS_PER_REPLY + 3))
        acts = parse_reply(line)[1]
        self.assertEqual(len(acts), MAX_COMMANDS_PER_REPLY + 1)
        self.assertEqual(acts[-1]["do"], "_rejected")
        self.assertIn("at most", acts[-1]["why"])


class FindCommands(unittest.TestCase):
    """`find "words"` answers from the app's own menus and touches nothing."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, front="Editor", say="make the heading stand out more"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": front})
        r = h.pilot.say(say)
        return h, h.wait_done(r["task_id"], timeout=20)

    def test_find_lists_matching_commands_with_shortcuts(self):
        h, done = self._run(['find "replace text"', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn('Editor menu commands like "replace text"', text)
        self.assertIn("Edit > Find > Find and Replace", text)
        self.assertIn("cmd+alt+f", text)
        self.assertEqual(h.world()["menu_pressed"], [])          # nothing was pressed
        self.assertIn('find "replace text" -> ', text)

    def test_find_then_run_what_it_found(self):
        h, done = self._run(['find "bold"', 'menu "Format > Font > Bold"', 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["menu_pressed"], ["Format > Font > Bold"])

    def test_commands_after_find_in_the_same_reply_wait_for_the_answer(self):
        h, done = self._run(['find "bold" ; key cmd+q', 'done "ok"'])
        log = h.fake("_fake.log")
        log = log.get("log", log) if isinstance(log, dict) else log
        self.assertEqual([e for e in log if e.get("method") == "key"], [])   # nothing after find ran
        self.assertIn("menu commands like", last_user_text(h.model.requests[1]["body"]))

    def test_nothing_like_it_says_where_else_to_look(self):
        h, done = self._run(['find "zzqx frobnicate"', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn('no menu command like "zzqx frobnicate"', text)
        self.assertIn("cmd+space", text)

    def test_the_same_question_twice_is_called_out(self):
        h, done = self._run(['find "bold"', 'find "bold"', 'done "ok"'])
        self.assertIn("You asked this before", last_user_text(h.model.requests[2]["body"]))

    def test_a_wrong_menu_name_gets_the_closest_by_meaning(self):
        h, done = self._run(['menu "Edit > Replace"', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn('no menu command "Edit > Replace"', text)
        self.assertIn("Closest by meaning: Edit > Find > Find and Replace", text)

    def test_the_index_is_kept_under_the_state_folder_only(self):
        h, done = self._run(['find "bold"', 'done "ok"'])
        d = os.path.join(h.pilot.cfg.state_dir, "discover")
        self.assertTrue(os.path.isdir(d) and os.listdir(d), "no cached index")

    def test_find_needs_words(self):
        from pilot.actions import InvalidAction, parse_reply
        self.assertEqual(parse_reply('find "export as pdf"')[1], [{"do": "find", "query": "export as pdf"}])
        with self.assertRaises(InvalidAction):
            parse_reply('find ""')


class SearchPanel(unittest.TestCase):
    """A system search panel takes the keyboard without becoming the app in
    front. The pilot must see it, type into it and read its results."""

    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _run(self, replies, say="I need the program for writing a letter, find it for me"):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            r = replies[min(n, len(replies)) - 1]
            return chunks(r(body) if callable(r) else r)
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say(say)
        return h, h.wait_done(r["task_id"], timeout=20)

    def test_the_panel_is_what_the_planner_sees(self):
        h, done = self._run(['key cmd+space', 'key escape', 'done "ok"'])
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn("Frontmost app: Search", text)
        self.assertIn("a panel over Files", text)
        self.assertIn("has the keyboard", text)
        self.assertIn("Frontmost app: Files", last_user_text(h.model.requests[2]["body"]))

    def test_search_read_the_results_then_open(self):
        h, done = self._run(['key cmd+space', 'type "edit"', 'key return', 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertIn("=Editor", last_user_text(h.model.requests[2]["body"]))     # the result is on the list
        self.assertEqual(h.world()["launched"], ["Editor"])
        self.assertEqual(h.world()["front"], "Editor")

    def test_the_whole_search_in_one_reply(self):
        h, done = self._run(['key cmd+space ; type "edit" ; key return', 'done "ok"'])
        self.assertTrue(done["ok"], done)
        self.assertEqual(h.world()["launched"], ["Editor"])
        self.assertEqual(len(h.model.requests), 2)

    def test_typing_into_the_panels_field_by_number(self):
        h, done = self._run(['key cmd+space', lambda b: 'type %d "mail" ; key return' % find(b, "", "textfield"), 'done "ok"'])
        self.assertEqual(h.world()["launched"], ["Mail"])


if __name__ == "__main__":
    unittest.main()


def _rows_ob(names, selected=(), app="Finder", window="Downloads", bundle="com.apple.finder"):
    """A Finder-like list: one row per name, some selected."""
    from pilot.observe import Candidate, Observation
    ob = Observation()
    ob.app = {"name": app, "bundle_id": bundle}
    ob.window = {"title": window}
    ob.candidates = []
    for i, n in enumerate(names, 1):
        el = {"id": "r%d" % i, "role": "AXRow", "title": "%s | Today | 2 KB" % n,
              "frame": [100, 100 + 22 * i, 400, 20], "selected": n in selected, "actions": []}
        ob.candidates.append(Candidate(i, el))
    ob.by_idx = dict((c.idx, c) for c in ob.candidates)
    return ob


class _Recorder(object):
    def __init__(self):
        self.calls = []

    def call(self, method, params, timeout=None):
        self.calls.append((method, dict(params)))
        return {"ok": True}


class OneOfSeveral(unittest.TestCase):
    """A double click on one of several selected items would open every one of them."""

    @staticmethod
    def _do(ob, raw):
        from pilot.actions import execute, ground
        a = validate(raw, ob)
        rec = _Recorder()
        execute(a, ground(a, ob), rec, lambda: None, ob)
        return rec.calls

    def test_the_named_row_is_selected_alone_before_it_is_opened(self):
        ob = _rows_ob(["Images", "song.mp3", "installer.dmg"], selected=("Images", "song.mp3", "installer.dmg"))
        calls = self._do(ob, {"do": "double_click", "target": 1})
        self.assertEqual([m for m, _ in calls], ["click", "click"])
        self.assertNotIn("count", calls[0][1])
        self.assertEqual(calls[1][1].get("count"), 2)

    def test_a_row_selected_on_its_own_is_just_opened(self):
        for sel in ((), ("Images",), ("song.mp3", "installer.dmg")):   # the last: the row is not part of the selection
            calls = self._do(_rows_ob(["Images", "song.mp3", "installer.dmg"], selected=sel), {"do": "double_click", "target": 1})
            self.assertEqual(len(calls), 1, sel)
            self.assertEqual(calls[0][1].get("count"), 2)

    def test_opening_many_selected_items_by_key_is_put_to_the_person(self):
        names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]
        tier = lambda sel: classify(validate({"do": "key", "combo": "cmd+down"}, _rows_ob(names, selected=sel)), None,
                                    _rows_ob(names, selected=sel)).tier
        self.assertEqual(tier(names[:2]), "low")
        self.assertEqual(tier(names[:4]), "medium")


class DragAndDrop(unittest.TestCase):
    def test_a_drag_onto_another_element_holds_and_dwells(self):
        ob = _rows_ob(["holiday.jpg", "Images"], selected=("holiday.jpg",))
        calls = OneOfSeveral._do(ob, {"do": "drag", "target": 1, "to": 2})
        self.assertEqual(calls[0][0], "drag")
        self.assertGreaterEqual(calls[0][1]["hold_ms"], 100)
        self.assertGreaterEqual(calls[0][1]["dwell_ms"], 100)
        self.assertEqual(validate({"do": "drag", "target": 1, "to": 2}, ob).describe(ob),
                         'drag [1] "holiday.jpg | Today | 2 KB" to [2] "Images | Today | 2 KB"')
        # a drag by a distance (a slider, a resize) stays quick
        calls = OneOfSeveral._do(ob, {"do": "drag", "target": 1, "dx": 40, "dy": 0})
        self.assertNotIn("hold_ms", calls[0][1])

    def test_the_next_look_says_whether_the_rows_left(self):
        from pilot.loop import _drag_names, _drag_outcome
        from pilot.actions import ground
        before = _rows_ob(["holiday.jpg", "logo.png", "Images", "cv.docx"], selected=("holiday.jpg", "logo.png"))
        a = validate({"do": "drag", "target": 1, "to": 3}, before)
        dc = _drag_names(a, ground(a, before).cand, before)
        self.assertEqual(dc["names"], ["holiday.jpg", "logo.png"])
        self.assertEqual(dc["dest"], "Images")
        worked = _drag_outcome(dc, _rows_ob(["Images", "cv.docx"]))
        self.assertIn("Your drag worked", worked)
        self.assertIn('"holiday.jpg", "logo.png"', worked)
        self.assertIn("moved nothing", _drag_outcome(dc, before))
        self.assertIn("but \"logo.png\" is still", _drag_outcome(dc, _rows_ob(["logo.png", "Images", "cv.docx"])))
        self.assertIsNone(_drag_outcome(dc, _rows_ob(["Images"], window="Images")))   # another window: nothing to say
        # not a drag and drop: a distance, or a row onto itself
        self.assertIsNone(_drag_names(validate({"do": "drag", "target": 1, "dx": 5, "dy": 0}, before), before.by_idx[1], before))

    def test_a_row_and_its_name_field_are_reported_once(self):
        from pilot.observe import changes_between
        prev = {"app": "Finder", "window": "Downloads", "names": {("row", "holiday.jpg | Today"): 1, ("textfield", "holiday.jpg"): 1,
                                                                 ("row", "Images | 0"): 1}, "values": {}, "cut": False}
        cur = {"app": "Finder", "window": "Downloads", "names": {("row", "Images | 0"): 1}, "values": {}, "cut": False}
        self.assertEqual(changes_between(prev, cur), ['Gone: row "holiday.jpg | Today".'])


class WhichOne(unittest.TestCase):
    """Text that is there more than once: a number after it says which."""

    DOC = "Kitchen rota\nParking\n\nKitchen rota\nEach team takes the kitchen for a week."

    def tearDown(self):
        if getattr(self, "h", None):
            self.h.close()

    def test_spelling(self):
        self.assertEqual(parse_command_line('select "Kitchen rota" 2'), [{"do": "select", "occurrence": 2, "text": "Kitchen rota"}])
        self.assertEqual(parse_command_line('select 3 "Kitchen rota" 2'),
                         [{"do": "select", "target": 3, "occurrence": 2, "text": "Kitchen rota"}])
        with self.assertRaises(InvalidAction):
            validate({"do": "select", "text": "x", "occurrence": 0}, Observation())

    def test_the_planner_is_told_how_to_say_which_and_it_works(self):
        seen = []

        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            seen.append(last_user_text(body))
            return chunks(['select "Kitchen rota"', 'select "Kitchen rota" 2', 'done "ok"'][min(n, 3) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"editor_text": self.DOC})
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        done = h.wait_done(h.pilot.say("make the second heading bold")["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertIn('select "Kitchen rota" 2 is the second', seen[1])
        self.assertEqual(h.world()["selection"], "Kitchen rota")
        self.assertEqual([e for e in h.events if e["event"] == "review"], [])


class PlannerMarks(unittest.TestCase):
    """A planner's own "!high" raises a card only on something that could do harm."""

    def test_marks_on_harmless_steps_are_dropped(self):
        ob = _rows_ob(["a.txt"])
        tier = lambda raw: classify(validate(raw, ob), None, ob).tier
        self.assertEqual(tier({"do": "key", "combo": "cmd+shift+n", "risk": "high"}), "low")
        self.assertEqual(tier({"do": "key", "combo": "cmd+a", "risk": "medium"}), "low")
        self.assertEqual(tier({"do": "scroll", "dy": 3, "risk": "high"}), "low")
        self.assertEqual(tier({"do": "key", "combo": "cmd+s", "risk": "high"}), "high")       # kept: it writes a file
        self.assertEqual(tier({"do": "key", "combo": "return", "risk": "high"}), "high")      # kept: it can commit anything


class HeldBackOnce(AfterANo):
    def test_a_risky_step_sent_again_behind_a_harmless_one_reaches_its_card(self):
        both = lambda b: "key cmd+c ; press %d" % find(b, "Move to Trash")
        h, done = self._run([self.SEL, both, both, 'done "Moved it to the Trash."'], "get rid of notes.txt", decide="allow")
        self.assertTrue(done["ok"], done)
        self.assertEqual(len([e for e in h.events if e["event"] == "review"]), 1)
        self.assertEqual(h.world()["trash"], ["notes.txt"])
        self.assertEqual([e for e in h.events if e["event"] == "state" and "stuck" in str(e.get("detail") or "")], [])


class AsWritten(unittest.TestCase):
    """Commands are read in the forms the element list and the history print them."""

    def test_a_name_with_quotes_inside_it(self):
        self.assertEqual(parse_command_line('press "Compress "Images""'), [{"do": "press", "name": 'Compress "Images"'}])
        self.assertEqual(parse_command_line('press "Save";key return'),
                         [{"do": "press", "name": "Save"}, {"do": "key", "combo": "return"}])
        from pilot.observe import Candidate, Observation, find_named
        ob = Observation()
        ob.candidates = [Candidate(1, {"id": "m", "role": "AXMenuItem", "title": "Compress \u201cImages\u201d",
                                       "frame": [0, 0, 80, 20], "actions": ["AXPress"]})]
        ob.by_idx = {1: ob.candidates[0]}
        self.assertEqual(find_named(ob, 'Compress "Images"')[0].idx, 1)

    def test_a_drag_as_the_history_prints_it_or_by_names(self):
        ob = _rows_ob(["contract.pdf", "cv.docx", "Documents"])
        for line in ('drag [1] "contract.pdf | Today | 2 KB" to [3] "Documents | Today"',
                     'drag 1 "contract.pdf" to 3 "Documents"', 'drag "contract.pdf" to "Documents"',
                     'drag [2] "contract.pdf" to [1] "Documents"',      # the numbers have moved: the names stand
                     "drag 1 to 3"):
            a = validate(parse_command_line(line)[0], ob)
            self.assertEqual((a.target, a.to), (1, 3), line)
        with self.assertRaises(InvalidAction):
            validate(parse_command_line('drag "nothing.txt" to "Documents"')[0], ob)


class WorkingMemory(unittest.TestCase):
    def tearDown(self):
        self.h.close()

    def test_a_reply_with_no_command_is_shown_back_once(self):
        prose = "The folder is open. I should open the Mail folder next.\n\nLet me open the Mail folder."

        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(prose if n == 1 else "wait 20" if n == 2 else 'done "ok"')
        self.h = h = Harness(rule)
        r = h.pilot.say("look in mail")
        h.wait_done(r["task_id"])
        m1, m2, m3 = (q["body"]["messages"] for q in h.model.requests[:3])
        self.assertEqual([m["role"] for m in m1], ["system", "user", "user"])
        self.assertEqual([m["role"] for m in m2], ["system", "user", "assistant", "user"])
        self.assertEqual(m2[2]["content"], prose)
        self.assertIn("Your last reply had no command", last_user_text(h.model.requests[1]["body"]))
        self.assertEqual([m["role"] for m in m3], ["system", "user", "user"])      # once

    def test_what_it_said_twelve_looks_ago_is_still_with_it(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n <= 9:
                return chunks("File %d mentions Larkspur.\nwait 10" % n)
            return chunks('done "ok"')
        self.h = h = Harness(rule)
        r = h.pilot.say("which files mention it")
        h.wait_done(r["task_id"])
        seen = last_user_text(h.model.requests[9]["body"])
        for n in range(1, 10):
            self.assertIn("File %d mentions Larkspur." % n, seen)


class DoneIsChecked(unittest.TestCase):
    def tearDown(self):
        self.h.close()

    def run_task(self, steps, after, **cfg):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n <= steps:
                return chunks("key %s" % "abcdefghijkl"[n - 1])
            if n == steps + 1:
                return chunks('done "all of it"')
            later = after if isinstance(after, list) else [after]
            return chunks(later[min(n - steps - 2, len(later) - 1)])
        self.h = h = Harness(rule, **cfg)
        r = h.pilot.say("do the long thing")
        h.wait_done(r["task_id"], timeout=20)
        return h

    def test_a_long_task_is_asked_once_to_match_done_to_the_goal(self):
        h = self.run_task(8, 'done "all of it"')
        check = h.model.requests[9]["body"]
        self.assertIn("Before this is finished", last_user_text(check))
        self.assertEqual([m["role"] for m in check["messages"]], ["system", "user", "assistant", "user"])
        self.assertEqual(check["messages"][2]["content"], 'done "all of it"')
        self.assertEqual(len(h.model.requests), 10)                    # the second done is taken
        self.assertEqual([e["ok"] for e in h.events if e["event"] == "task_done"], [True])

    def test_the_check_can_send_it_back_to_work(self):
        h = self.run_task(8, ["key z", 'done "now it is"'])
        # after the check it worked on (key z), and its next done is not checked again
        self.assertEqual(len(h.model.requests), 11)
        self.assertEqual(sum("Before this is finished" in last_user_text(q["body"]) for q in h.model.requests), 1)

    def test_a_short_task_is_not_held_up(self):
        h = self.run_task(3, 'done "all of it"')
        self.assertEqual(len(h.model.requests), 4)

    def test_it_can_be_turned_off(self):
        h = self.run_task(8, 'done "all of it"', done_check_after=0)
        self.assertEqual(len(h.model.requests), 9)


class SaidButNoCommand(unittest.TestCase):
    """A reply that describes the next step and stops gets one short second
    call that writes the command for it."""
    PROSE = ("I can see the folder. There is still an untitled folder that needs a new name. "
             "Let me rename it first, then move the files into it.")

    def tearDown(self):
        self.h.close()

    def run_task(self, second, **cfg):
        def rule(body, idx, srv):
            sysmsg = body["messages"][0]["content"]
            if sysmsg.startswith("You write one command line"):
                srv.state["restate"] = srv.state.get("restate", 0) + 1
                srv.state["restate_user"] = body["messages"][-1]["content"]
                return chunks(second)
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(self.PROSE if n == 1 else 'done "ok"')
        self.h = h = Harness(rule, restate=True, **cfg)
        r = h.pilot.say("tidy up")
        h.wait_done(r["task_id"], timeout=20)
        return h, r

    def test_the_command_for_what_it_said_runs(self):
        h, r = self.run_task("key return")
        self.assertEqual(h.model.state["restate"], 1)
        self.assertIn("Elements (", h.model.state["restate_user"])
        self.assertIn("Let me rename it first", h.model.state["restate_user"])
        keys = [x["params"]["combo"] for x in h.input_log() if x["method"] == "key" and x["status"] == "ok"]
        self.assertEqual(keys, ["return"])
        j = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "restate"]
        self.assertEqual([x["ok"] for x in j], [True])
        # the look after it carries no complaint about a reply with no command
        self.assertNotIn("had no command", last_user_text(h.model.requests[-1]["body"]))

    def test_a_second_pass_that_is_not_a_command_changes_nothing(self):
        h, r = self.run_task("I would rename the folder.")
        self.assertEqual([x for x in h.input_log() if x["method"] in ("key", "click", "type")], [])
        notes = [last_user_text(q["body"]) for q in h.model.requests
                 if not q["body"]["messages"][0]["content"].startswith("You write one command line")]
        self.assertTrue(any("Your last reply had no command" in n for n in notes))

    def test_the_second_pass_cannot_end_the_task(self):
        h, r = self.run_task('done "nothing to do"')
        notes = [last_user_text(q["body"]) for q in h.model.requests
                 if not q["body"]["messages"][0]["content"].startswith("You write one command line")]
        self.assertTrue(any("Your last reply had no command" in n for n in notes))
        j = [x for x in h.pilot.journal.history(r["task_id"]) if x.get("kind") == "restate"]
        self.assertEqual([x["ok"] for x in j], [False])

    def test_what_it_writes_is_still_reviewed(self):
        # the second pass has no way round the review of a risky command
        h, r = self.run_task('type "rm -rf ~/Documents" !high', high_review_ms=300)
        self.assertEqual([x for x in h.input_log() if x["method"] == "type" and x["status"] == "ok"], [])
        self.assertTrue([e for e in h.events if e["event"] == "review"])


class EmptyDone(unittest.TestCase):
    def tearDown(self):
        self.h.close()

    def test_done_with_nothing_done_and_nothing_said_is_questioned(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['done ""', "key a", 'done "pressed a"'][min(n, 3) - 1])
        self.h = h = Harness(rule)
        r = h.pilot.say("crop the picture")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertIn("Before this is finished", last_user_text(h.model.requests[1]["body"]))
        self.assertEqual(len(h.model.requests), 3)
        self.assertEqual(done["summary"], "pressed a")

    def test_an_answer_with_nothing_to_do_is_not_held_up(self):
        def rule(body, idx, srv):
            return chunks('done "Safari is open."')
        self.h = h = Harness(rule)
        r = h.pilot.say("is safari open")
        h.wait_done(r["task_id"], timeout=20)
        self.assertEqual(len(h.model.requests), 1)


class FileSearch(unittest.TestCase):
    """`search "words"` answers from the disk (names and the text of plain documents) and touches nothing."""

    def setUp(self):
        import tempfile
        self.dir = os.path.realpath(tempfile.mkdtemp(prefix="pilot-search-"))
        os.makedirs(os.path.join(self.dir, "Contracts", "2031"))
        os.makedirs(os.path.join(self.dir, "Notes"))
        os.makedirs(os.path.join(self.dir, ".hidden"))
        def put(rel, text, mode="w"):
            with open(os.path.join(self.dir, rel), mode) as f:
                f.write(text)
        put("Contracts/2031/supply.txt", "This agreement is between Quillfeather\nPartners and the supplier.")
        put("Contracts/2031/renewal.rtf", r"{\rtf1\ansi{\fonttbl\f0\fswiss Helvetica;}\f0\fs24 Renewal for \b Quillfeather Partners\b0  next year.\par}")
        put("Notes/quillfeather-pen.txt", "A quill is a feather. Partners in ink.")
        put("Notes/scan.pdf", b"%PDF-1.4 Quillfeather Partners", "wb")
        put(".hidden/x.txt", "Quillfeather Partners")

    def tearDown(self):
        import shutil
        shutil.rmtree(self.dir, ignore_errors=True)
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_phrase_in_text_and_words_in_names(self):
        from pilot import search
        r = search.search("quillfeather  PARTNERS", [self.dir])
        self.assertEqual(sorted(os.path.relpath(p, self.dir) for p, _, _ in r.hits),
                         ["Contracts/2031/renewal.rtf", "Contracts/2031/supply.txt"])   # the phrase, across a line break and RTF marks
        self.assertEqual(r.unread, {"pdf": 1})          # said, not counted as a miss
        self.assertEqual(r.read, 3)                     # the hidden folder is not entered
        said = search.render(r, "Quillfeather Partners")
        self.assertIn("2 found", said)
        self.assertIn("1 .pdf", said)
        self.assertNotIn("quillfeather-pen", said)      # both words, but not the phrase and not both in the name
        r = search.search("pen quillfeather", [self.dir])
        self.assertEqual([(os.path.basename(p), k) for p, k, _ in r.hits], [("quillfeather-pen.txt", "name")])
        r = search.search("nothing like this", [self.dir])
        self.assertIn("No file under", search.render(r, "nothing like this"))
        self.assertIn("No folder is in front", search.render(search.search("x", []), "x"))

    def test_the_budget_running_out_is_said(self):
        from pilot import search
        r = search.search("quillfeather partners", [self.dir], max_files=1)
        self.assertTrue(r.stopped)
        self.assertIn("ran out of time", search.render(r, "quillfeather partners"))

    def test_the_loop_answers_from_the_folder_in_front_and_touches_nothing(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['search "Quillfeather Partners" ; key cmd+q', 'done "ok"'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"documents": {"Files": self.dir}})
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("gather the Quillfeather Partners papers")
        done = h.wait_done(r["task_id"], timeout=20)
        text = last_user_text(h.model.requests[1]["body"])
        self.assertIn("2 found", text)
        self.assertIn("Contracts/2031/supply.txt", text)
        self.assertIn('search "Quillfeather Partners" -> 2 files', text)
        log = h.fake("_fake.log")
        log = log.get("log", log) if isinstance(log, dict) else log
        self.assertEqual([e for e in log if e.get("method") in ("key", "click", "type", "ax_press")], [])

    def test_what_was_found_stays_with_every_later_look(self):
        # told once, a planner found the files, made a folder, and searched seven more times to recall them
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['search "Quillfeather Partners"', "activate \"Editor\"", "key cmd+a", 'done "ok"'][min(n, 4) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"documents": {"Files": self.dir}})
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("gather the Quillfeather Partners papers")
        h.wait_done(r["task_id"], timeout=20)
        self.assertGreaterEqual(len(h.model.requests), 4)
        for q in h.model.requests[2:4]:                      # two and three looks later, in another window
            text = last_user_text(q["body"])
            self.assertIn('[Disk search for "Quillfeather Partners"]', text)
            self.assertIn("    Contracts/2031/supply.txt", text)
            self.assertIn("    Contracts/2031/renewal.rtf", text)
            self.assertNotIn("quillfeather-pen", text)       # a name with one of the words is not the phrase

    def test_a_search_cut_short_does_not_forget_what_an_earlier_one_found(self):
        from unittest import mock
        from pilot import loop as L
        real, calls = L.file_search.search, []

        def cut_second(q, roots, **kw):
            res = real(q, roots, **kw)
            calls.append(q)
            if len(calls) > 1:
                res.hits, res.stopped = res.hits[:1], True
            return res

        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['search "Quillfeather Partners"', 'search "Quillfeather Partners"', 'done "ok"'][min(n, 3) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.config", {"documents": {"Files": self.dir}})
        h.fake("_fake.front", {"app": "Files"})
        with mock.patch.object(L.file_search, "search", cut_second):
            r = h.pilot.say("gather the Quillfeather Partners papers")
            h.wait_done(r["task_id"], timeout=20)
        text = last_user_text(h.model.requests[2]["body"])
        self.assertEqual(len(calls), 2)
        self.assertIn("    Contracts/2031/supply.txt", text)
        self.assertIn("    Contracts/2031/renewal.rtf", text)

    def test_with_no_folder_in_front_tests_never_walk_the_home_folder(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            return chunks(['search "anything"', 'done "ok"'][min(n, 2) - 1])
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Editor"})
        r = h.pilot.say("find my notes")
        h.wait_done(r["task_id"], timeout=20)
        self.assertIn("No folder is in front", last_user_text(h.model.requests[1]["body"]))
