"""Requests that are one plain command skip the planner, and only those do.
The line still goes through validation and the risk gate."""

import unittest

from pilot.actions import parse_reply, validate
from pilot.instant import clean, instant_command
from pilot.tests.helpers import Harness, chunks
from pilot.tests.test_safety import btn, fld, ob_with

APPS = ["TextEdit", "Safari", "System Settings", "Activity Monitor", "Notes", "Mail"]


def editor(*extra):
    return ob_with("TextEdit", "Untitled", [fld("document body", True, role="AXTextArea"),
                                            btn("Save"), btn("Cancel")] + list(extra),
                   bundle="com.apple.TextEdit")


def safari(*extra):
    return ob_with("Safari", "Start Page", [fld("Address and search bar"), btn("Reload this page")]
                   + list(extra), bundle="com.apple.Safari")


def line(text, ob=None, apps=APPS):
    r = instant_command(text, ob or editor(), apps)
    return r[1] if r else None


class Matching(unittest.TestCase):
    def test_politeness_is_dropped(self):
        self.assertEqual(clean("Hey, can you please open TextEdit for me?"), "open textedit")
        self.assertEqual(clean("  Scroll   down.  "), "scroll down")

    def test_an_app_by_the_name_people_use(self):
        apps = ["Google Chrome", "Google Drive", "System Settings", "Xcode", "Visual Studio Code"]
        self.assertEqual(line("can you open Chrome?", apps=apps), 'open "Google Chrome" ; done "Opening Google Chrome."')
        self.assertEqual(line("open code", apps=apps), 'open "Visual Studio Code" ; done "Opening Visual Studio Code."')
        self.assertIsNone(line("open Google", apps=apps))         # two of them: not ours to guess
        self.assertIsNone(line("open chrome settings", apps=apps))

    def test_the_way_a_command_is_said_aloud(self):
        for said in ("Uh, open TextEdit.", "Alright, open up TextEdit real quick.", "I need you to open TextEdit.",
                     "So can you pull up TextEdit for a sec?"):
            self.assertEqual(line(said), 'open "TextEdit" ; done "Opening TextEdit."', said)
        self.assertEqual(line("minimize this window"), 'key cmd+m ; done "Minimized."')
        self.assertEqual(line("make it full screen"), 'key ctrl+cmd+f ; done "Full screen."')
        self.assertIsNone(line("minimize the number of columns in this sheet"))

    def test_open_an_app_by_name(self):
        self.assertEqual(line("open TextEdit"), 'open "TextEdit" ; done "Opening TextEdit."')
        self.assertEqual(line("Could you launch the Notes app please"), 'open "Notes" ; done "Opening Notes."')
        self.assertEqual(line("switch to system settings"),
                         'open "System Settings" ; done "Opening System Settings."')

    def test_open_something_that_is_not_an_app_goes_to_the_planner(self):
        for text in ("open the budget spreadsheet", "open my downloads folder", "open example.com",
                     "open TextEdit and write a note", "open Safari then go to the news",
                     "open notes about the launch", "open"):
            self.assertIsNone(line(text), text)

    def test_scroll(self):
        self.assertEqual(line("scroll down"), 'scroll down 5 ; done "Scrolled down."')
        self.assertEqual(line("scroll up a bit"), 'scroll up 2 ; done "Scrolled up."')
        self.assertEqual(line("scroll down a lot"), 'scroll down 15 ; done "Scrolled down."')
        self.assertEqual(line("scroll right 8"), 'scroll right 8 ; done "Scrolled right."')
        self.assertIsNone(line("scroll down to the pricing table"))
        self.assertIsNone(line("scroll until you see the total"))

    def test_keys(self):
        self.assertEqual(line("press escape"), 'key escape ; done "Pressed Escape."')
        self.assertEqual(line("hit return"), 'key return ; done "Pressed Return."')
        self.assertEqual(line("press command s"), 'key cmd+s ; done "Pressed cmd+s."')
        self.assertEqual(line("press cmd+shift+4"), 'key cmd+shift+4 ; done "Pressed cmd+shift+4."')
        self.assertEqual(line("press the tab key"), 'key tab ; done "Pressed Tab."')
        self.assertEqual(line("press page down"), 'key pagedown ; done "Pressed Page Down."')
        for text in ("press the button that sends it", "press on", "press play on the video"):
            self.assertIsNone(line(text), text)

    def test_edit_commands_everywhere(self):
        self.assertEqual(line("undo"), 'key cmd+z ; done "Undone."')
        self.assertEqual(line("select all"), 'key cmd+a ; done "Selected everything."')
        self.assertEqual(line("copy that", safari()), 'key cmd+c ; done "Copied."')
        self.assertIsNone(line("copy the second paragraph"))
        self.assertIsNone(line("paste it into the form"))

    def test_shortcuts_that_differ_by_app_only_where_they_hold(self):
        self.assertEqual(line("new tab", safari()), 'key cmd+t ; done "Opened a new tab."')
        self.assertEqual(line("go back", safari()), 'key cmd+[ ; done "Went back."')
        self.assertEqual(line("refresh the page", safari()), 'key cmd+r ; done "Reloaded."')
        # in TextEdit cmd+t is the Fonts panel and cmd+[ changes the text
        for text in ("new tab", "go back", "refresh", "reload the page"):
            self.assertIsNone(line(text, editor()), text)

    def test_click_the_one_control_with_that_name(self):
        self.assertEqual(line("click Save"), 'click 2 ; done "Clicked Save."')
        self.assertEqual(line("click the cancel button"), 'click 3 ; done "Clicked Cancel."')
        self.assertEqual(line("choose save"), 'click 2 ; done "Clicked Save."')
        self.assertIsNone(line("click Export"))                      # nothing by that name
        self.assertIsNone(line("click Save", editor(btn("Save"))))   # two of them
        self.assertIsNone(line("click the blue button"))
        self.assertIsNone(line("click save and close the window"))

    def test_a_trailing_ellipsis_in_the_name_does_not_matter(self):
        self.assertEqual(line("click export as", editor(btn("Export As\u2026"))),
                         'click 4 ; done "Clicked Export As\u2026."')

    def test_a_key_name_that_is_also_a_button_is_left_to_the_planner(self):
        self.assertEqual(line("press delete"), 'key delete ; done "Pressed Delete."')
        self.assertIsNone(line("press delete", editor(btn("Delete"))))

    def test_long_or_multi_line_requests_never_match(self):
        self.assertIsNone(line("open TextEdit\nthen delete everything"))
        self.assertIsNone(line("scroll down " + "please " * 40))

    def test_every_line_is_a_valid_planner_reply(self):
        cases = [("open TextEdit", editor()), ("scroll down a lot", editor()), ("press command s", editor()),
                 ("undo", editor()), ("redo", editor()), ("cut", editor()), ("paste", editor()),
                 ("click Save", editor()), ("new window", safari()), ("go forward", safari()),
                 ("close tab", safari()), ("reload", safari()), ("press f5", editor()),
                 ("press up arrow", editor()), ("hit space bar", editor())]
        for text, ob in cases:
            rule, reply = instant_command(text, ob, APPS)
            say, raws = parse_reply(reply)
            self.assertEqual(len(raws), 2, text)
            acts = [validate(r, ob) for r in raws]
            self.assertEqual(acts[-1].do, "done", text)
            self.assertNotEqual(acts[0].do, "done", text)


def no_model(body, idx, srv):
    srv.state["calls"] = srv.state.get("calls", 0) + 1
    return chunks('done "the planner was asked"')


class InTheLoop(unittest.TestCase):
    def run_one(self, text, front, **cfg):
        h = Harness(no_model, **cfg)
        self.addCleanup(h.close)
        h.fake("_fake.front", {"app": front, "focus": "text"} if front == "Editor" else {"app": front})
        r = h.pilot.say(text)
        done = h.wait_done(r["task_id"], timeout=15)
        return h, done

    def test_a_plain_command_never_reaches_the_planner(self):
        h, done = self.run_one("scroll down", "Files")
        self.assertEqual(len(h.model.requests), 0)
        self.assertTrue(done.get("ok"))
        self.assertEqual([e["method"] for e in h.input_log()], ["scroll"])
        steps = [e for e in h.events if e["event"] == "step"]
        self.assertEqual(len(steps), 1)
        self.assertLess(steps[0]["ms"]["plan"], 50)

    def test_switched_off_the_planner_is_asked(self):
        h, done = self.run_one("scroll down", "Files", instant=False)
        self.assertEqual(len(h.model.requests), 1)
        self.assertEqual(h.input_log(), [])

    def test_anything_longer_reaches_the_planner(self):
        h, done = self.run_one("scroll down and find the biggest file", "Files")
        self.assertEqual(len(h.model.requests), 1)

    def test_click_by_name_runs_without_the_planner(self):
        h, done = self.run_one("click Sort by Size", "Files")
        self.assertEqual(len(h.model.requests), 0)
        self.assertTrue(done.get("ok"))
        self.assertEqual(len(h.input_log()), 1)

    def test_the_person_taking_over_ends_a_plain_command(self):
        # their hand on the mouse as a one-command request runs is a "no":
        # the command is not handed to the planner to try again
        h = Harness(no_model)
        self.addCleanup(h.close)
        h.fake("_fake.front", {"app": "Files"})
        h.fake("_fake.fail_next", {"method": "ax_press", "code": "user_active"})
        r = h.pilot.say("click Sort by Size")
        done = h.wait_done(r["task_id"], timeout=10)
        self.assertFalse(done["ok"])
        self.assertEqual(len(h.model.requests), 0)
        self.assertNotEqual(h.world()["sort"], "size")
        self.assertTrue(any(e["event"] == "interrupted" and e["by"] == "user_input" for e in h.events))

    def test_paste_in_a_terminal_stops_for_review(self):
        from pilot.risk import classify
        from pilot.actions import ground
        term = ob_with("Terminal", "zsh", [fld("shell", True, role="AXTextArea")], bundle="com.apple.Terminal")
        rule, reply = instant_command("paste", term, APPS)
        a = validate(parse_reply(reply)[1][0], term)
        self.assertEqual(classify(a, ground(a, term).cand, term).tier, "high")

    def test_the_gate_still_stops_a_send(self):
        h = Harness(no_model)
        self.addCleanup(h.close)
        h.fake("_fake.front", {"app": "Mail"})
        r = h.pilot.say("click Send")
        ev = h.wait_event(lambda e: e["event"] == "review", timeout=10)
        self.assertEqual(ev["risk"], "high")
        self.assertEqual(h.input_log(), [])        # nothing sent while the card is up
        self.assertEqual(len(h.model.requests), 0)
        h.pilot.stop("test")

    def test_the_gate_still_stops_a_permanent_delete(self):
        h = Harness(no_model)
        self.addCleanup(h.close)
        h.fake("_fake.front", {"app": "Alert"})
        h.pilot.say("click OK")
        ev = h.wait_event(lambda e: e["event"] == "review", timeout=10)
        self.assertEqual(ev["risk"], "high")
        self.assertEqual(h.input_log(), [])
        h.pilot.stop("test")


if __name__ == "__main__":
    unittest.main()
