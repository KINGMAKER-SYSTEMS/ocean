"""The short reply format: command lines, prose around them, streaming."""
import unittest

from pilot.actions import InvalidAction, parse_command_line, parse_reply
from pilot.model import ActionScanner, LineScanner


class CommandLineTests(unittest.TestCase):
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
