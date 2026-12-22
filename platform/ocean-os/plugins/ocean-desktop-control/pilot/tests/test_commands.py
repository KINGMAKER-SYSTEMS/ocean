"""The short reply format: command lines, prose around them, streaming."""
import unittest

from pilot.actions import InvalidAction, parse_command_line, parse_reply
from pilot.model import ActionScanner, LineScanner


class CommandLineTests(unittest.TestCase):
    def test_forms_a_fast_planner_writes(self):
        got = parse_command_line("click @338,535 ; wait 400ms ; wait 2s ; wait")
        self.assertEqual(got[0]["target"], {"x": 338, "y": 535})
        self.assertEqual([a["ms"] for a in got[1:]], [400, 2000, 500])

    def test_a_second_thought_after_a_finished_command_is_dropped(self):
        """27 of 430 live replies of one model had one."""
        got = parse_command_line('activate "Finder" ; look "the file list"</br>Actually: activate "Finder" ; key cmd+o')
        self.assertEqual([a["do"] for a in got], ["activate", "look"])
        self.assertEqual(got[1]["query"], "the file list")
        self.assertEqual(parse_command_line('type "a <br> b"')[0]["text"], "a <br> b")

    def test_a_models_own_markup_after_a_command_is_dropped(self):
        got = parse_command_line('look "the top result"</\uff5c\uff5cDSML\uff5c\uff5c parameter>')
        self.assertEqual([(a["do"], a["query"]) for a in got], [("look", "the top result")])
        got = parse_command_line('type "a </\uff5cDSML\uff5c b>"')          # inside the quotes it is the person's text
        self.assertEqual(got[0]["text"], "a </\uff5cDSML\uff5c b>")

    def test_each_command(self):
        cases = [
            ("press 14", [{"do": "press", "target": 14}]),
            ("Press [14]", [{"do": "press", "target": 14}]),
            ("click 3", [{"do": "click", "target": 3}]),
            ("click 512 300", [{"do": "click", "target": {"x": 512, "y": 300}}]),
            ("dclick 23", [{"do": "double_click", "target": 23}]),
            ("rclick 7", [{"do": "right_click", "target": 7}]),
            ('type "hello"', [{"do": "type", "text": "hello"}]),
            ('type 3 "a\\nb"', [{"do": "type", "target": 3, "text": "a\nb"}]),
            ("key cmd+s", [{"do": "key", "combo": "cmd+s"}]),
            ("key Command+Shift+G", [{"do": "key", "combo": "cmd+shift+g"}]),
            ("scroll 5 down 8", [{"do": "scroll", "target": 5, "dy": 8}]),
            ("scroll up", [{"do": "scroll", "dy": -5}]),
            ("scroll left 3", [{"do": "scroll", "dx": -3}]),
            ("drag 4 to 9", [{"do": "drag", "target": 4, "to": 9}]),
            ('open "TextEdit"', [{"do": "open", "app": "TextEdit"}]),
            ("open Safari", [{"do": "open", "app": "Safari"}]),
            ('activate "Finder"', [{"do": "activate", "app": "Finder"}]),
            ("wait 500", [{"do": "wait", "ms": 500}]),
            ('done "Saved it."', [{"do": "done", "summary": "Saved it."}]),
            ("done", [{"do": "done", "summary": ""}]),
            ('ask "Which folder?"', [{"do": "ask", "question": "Which folder?"}]),
            ("press 9 !high", [{"do": "press", "risk": "high", "target": 9}]),
            ("key cmd+delete !medium", [{"do": "key", "risk": "medium", "combo": "cmd+delete"}]),
            ("`press 2`", [{"do": "press", "target": 2}]),
        ]
        for line, want in cases:
            self.assertEqual(parse_command_line(line), want, line)

    def test_batch_and_quoted_separator(self):
        got = parse_command_line('dclick 23 ; type "a; b" ; key return')
        self.assertEqual(got, [{"do": "double_click", "target": 23},
                               {"do": "type", "text": "a; b"},
                               {"do": "key", "combo": "return"}])

    def test_prose_is_not_a_command(self):
        for line in ["press the Save button", "open TextEdit to write the note",
                     "key point: the file is saved", "done with the first step",
                     "I need to select both PDFs.", "type the note into the document",
                     "wait for the dialog", "click on row 3 then save",
                     '{"actions":[{"do":"press","target":1}]}', "```", "",
                     'type "unterminated', "scroll the list down"]:
            with self.assertRaises(InvalidAction, msg=line):
                parse_command_line(line)

    def test_reply_with_a_thought_first(self):
        say, acts = parse_reply("I need to use Find and Replace.\n\nkey cmd+f")
        self.assertEqual(acts, [{"do": "key", "combo": "cmd+f"}])
        self.assertEqual(say, "I need to use Find and Replace.")

    def test_json_still_wins(self):
        say, acts = parse_reply('{"say":"ok","actions":[{"do":"press","target":4}]}')
        self.assertEqual((say, acts), ("ok", [{"do": "press", "target": 4}]))

    def test_nothing_usable(self):
        with self.assertRaises(InvalidAction):
            parse_reply("I am not sure what to do here.")


class LineScannerTests(unittest.TestCase):
    def _run(self, pieces):
        sc, ls, events = ActionScanner(), LineScanner(), []
        for p in pieces:   # as ModelClient.stream_reply does: stop at the first "top"
            for ev in sc.feed(p):
                events.append(ev)
                if ev[0] == "top":
                    return events
            if sc.top_start < 0 and not sc.actions_emitted:
                for ev in ls.feed(sc.vis, said=sc.say_sent):
                    events.append(ev)
                    if ev[0] == "top":
                        return events
        return events

    def test_command_runs_at_the_newline(self):
        ev = self._run(["pre", "ss 4", "1\n", "press 9\n"])
        self.assertEqual(ev[0], ("action", {"do": "press", "target": 41}))
        self.assertEqual(ev[1][0], "top")
        self.assertEqual(len(ev), 2)   # the second line is never read

    def test_thought_then_command(self):
        ev = self._run(["Let me close this dialog first.\n", "\n", "press 77\n"])
        self.assertEqual(ev[0], ("say", "Let me close this dialog first."))
        self.assertEqual(ev[1], ("action", {"do": "press", "target": 77}))

    def test_unfinished_line_waits(self):
        self.assertEqual(self._run(["press 4"]), [])

    def test_json_reply_is_left_to_the_json_scanner(self):
        ev = self._run(['{"actions":[{"do":"press","target":4}]}\n'])
        self.assertEqual([e[0] for e in ev], ["action", "top"])

    def test_a_report_that_says_the_goal_is_met_is_the_done_command(self):
        ev = self._run(["# Goal Achieved\n", "\n", "The note was saved as Launch update.\n", "- typed it\n"])
        self.assertEqual(ev[0], ("say", "# Goal Achieved"))
        self.assertEqual(ev[1], ("action", {"do": "done", "summary": "The note was saved as Launch update."}))
        self.assertEqual(ev[2][0], "top")
        self.assertEqual(len(ev), 3)   # the rest of the report is never read

    def test_goal_met_then_the_done_command_keeps_its_summary(self):
        ev = self._run(["The goal is achieved.\n", 'done "macOS Tahoe 26.5.2"\n'])
        self.assertEqual(ev[1], ("action", {"do": "done", "summary": "macOS Tahoe 26.5.2"}))

    def test_what_counts_as_saying_the_goal_is_met(self):
        from pilot.actions import prose_done
        for yes in ("# Goal Achieved", "Task complete.", "**The task is now complete**", "All done!",
                    "The goal has been achieved.", "Finished."):
            self.assertTrue(prose_done(yes), yes)
        for no in ("The note is typed. Now save it.", "Goal: achieved later",
                   "The task is complete, but the save panel is still open so press Save",
                   "I achieved the goal of opening TextEdit, next save", "Done with the first file, now the second"):
            self.assertFalse(prose_done(no), no)

    def test_a_whole_reply_with_no_command_that_says_done(self):
        self.assertEqual(parse_reply("Task complete.")[1], [{"do": "done", "summary": "Done."}])


class ProseCutoff(unittest.TestCase):
    """A reply that is only a report is not read to the end."""

    def _client(self, pieces):
        from pilot.model import ModelCall, ModelClient
        c = ModelClient("http://127.0.0.1:9/v1", "m")
        seen = []

        def stream(messages, call, max_tokens=None, extra=None):
            for p in pieces:
                seen.append(p)
                call.text += p
                yield p
        c.stream = stream
        return c, ModelCall(), seen

    def test_stops_after_the_limit_of_prose_lines(self):
        pieces = ["I looked at the window.\n", "It has a toolbar.\n", "There is a sidebar.\n",
                  "The files are listed.\n", "Fifth line.\n", "press 4\n"]
        c, call, seen = self._client(pieces)
        ev = list(c.stream_reply([], call, prose_limit=4))
        self.assertEqual([e[0] for e in ev], ["say", "end"])
        self.assertEqual(len(seen), 4)

    def test_no_limit_reads_to_the_command(self):
        pieces = ["One.\n", "Two.\n", "Three.\n", "Four.\n", "Five.\n", "press 4\n"]
        c, call, seen = self._client(pieces)
        ev = list(c.stream_reply([], call))
        self.assertEqual([e[0] for e in ev], ["say", "action", "top", "end"])



class ClearField(unittest.TestCase):
    def test_empty_text_clears_a_named_field_and_keeps_the_batch(self):
        say, acts = parse_reply('type 3 "" ; key cmd+shift+g ; type "~/bench"')
        self.assertEqual([a["do"] for a in acts], ["type", "key", "type"])
        self.assertEqual(acts[0]["target"], 3)
        self.assertEqual(acts[0]["text"], "")

    def test_bare_empty_type_is_still_rejected(self):
        with self.assertRaises(InvalidAction):
            parse_reply('type ""')


if __name__ == "__main__":
    unittest.main()
