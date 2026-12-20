"""Unit tests for the replay scorecard. No network, no screen.

    /usr/bin/python3 -m unittest discover -s bench/replay -t . -p "test_*.py"
"""
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout, redirect_stderr

from bench.replay import run as replay_run
from bench.replay.cases import (Case, add_memory, load_cases, parse_element_line, parse_elements,
                                system_prompt, system_without_know_how)
from bench.replay.grade import check_rules, grade_reply, resolve

HERE = os.path.dirname(os.path.abspath(__file__))
EXAMPLE = os.path.join(HERE, "example_cases.json")


def example(cid):
    return next(c for c in load_cases([EXAMPLE]) if c.id == cid)


class ElementParsing(unittest.TestCase):
    def test_line_forms(self):
        self.assertEqual(parse_element_line('12 button "New Folder"'),
                         {"idx": 12, "role": "button", "name": "New Folder", "value": None,
                          "flags": [], "at": None})
        e = parse_element_line('9 textfield =Tide table (focused)')
        self.assertEqual((e["name"], e["value"], e["flags"]), ("", "Tide table", ["focused"]))
        e = parse_element_line('5 popupbutton "Where:" =Pictures @301,273')
        self.assertEqual((e["name"], e["value"], e["at"]), ("Where:", "Pictures", (301, 273)))
        e = parse_element_line('7 row "a | b" (selected,disabled)')
        self.assertEqual(e["flags"], ["selected", "disabled"])
        e = parse_element_line('[4] button "Old format"')
        self.assertEqual((e["idx"], e["name"]), (4, "Old format"))
        self.assertIsNone(parse_element_line("Last actions:"))
        self.assertIsNone(parse_element_line("  key cmd+s -> ok"))

    def test_only_after_elements_header(self):
        els = parse_elements(example("quill-save-panel/no-memory").observation)
        self.assertEqual([e["idx"] for e in els], list(range(1, 13)))


class Memory(unittest.TestCase):
    def test_location_and_places_where_the_pilot_prints_them(self):
        obs = "Frontmost app: X\nWindow: Doc\nRunning apps: X\nElements (number role \"name\" =value flags):\n1 button \"A\""
        out = add_memory(obs, "/tmp/demo", ['Y window "Box" is at /tmp/box'])
        self.assertEqual(out.split("\n")[:5], [
            "Frontmost app: X", "Window: Doc (location: /tmp/demo)",
            "Places seen earlier in this task:", '  Y window "Box" is at /tmp/box', "Running apps: X"])

    def test_case_from_file_gets_memory(self):
        c = example("quill-save-panel/memory")
        self.assertIn("Places seen earlier in this task:\n  Filebox window \"Harbor\" is at /Users/demo/Harbor",
                      c.observation)
        self.assertEqual(len(c.elements), 12)
        self.assertIn("(location: /Users/demo/Harbor/old notes.qp)", example("quill-new-doc").observation)

    def test_messages_shape(self):
        m = example("quill-new-doc").messages("SYS")
        self.assertEqual([x["role"] for x in m], ["system", "user", "user"])
        self.assertTrue(m[1]["content"].startswith("Goal: Start a new"))


class Prompts(unittest.TestCase):
    def test_baseline_drops_know_how_and_its_example(self):
        cur = system_prompt("current")
        base = system_prompt("baseline")
        self.assertNotIn("Mac know-how", base)
        self.assertNotIn("cmd+shift+g", base)
        self.assertIn("Examples of whole replies:", base)
        self.assertIn("Rules:", base)
        self.assertLess(len(base), len(cur))

    def test_strip_on_synthetic_text(self):
        s = "Intro.\n\nRules:\n- a\n\nMac know-how:\n- x\n- y\n\nExamples:\npress 1\n\nkey cmd+shift+g ; type \"/a\""
        self.assertEqual(system_without_know_how(s), "Intro.\n\nRules:\n- a\n\nExamples:\npress 1")


class Grading(unittest.TestCase):
    def setUp(self):
        self.c = example("quill-save-panel/no-memory")
        self.m = example("quill-save-panel/memory")

    def g(self, case, text):
        return grade_reply(case, text)

    def test_go_to_folder_with_and_without_path(self):
        self.assertTrue(self.g(self.c, "key cmd+shift+g")["correct"])
        r = self.g(self.m, 'key Cmd+Shift+G ; type "/Users/demo/Harbor/" ; key return')
        self.assertTrue(r["correct"], r)
        self.assertEqual(r["matched"], "go-to-folder field")
        self.assertEqual(r["n_commands"], 3)
        self.assertFalse(self.g(self.m, 'key cmd+shift+g ; type "/Users/demo/Elsewhere"')["correct"])

    def test_names_resolve_from_numbers(self):
        r = self.g(self.c, "The folder menu should list it.\npress 5")
        self.assertTrue(r["correct"])
        self.assertEqual(r["matched"], "Where menu")
        self.assertFalse(self.g(self.c, "press 4")["correct"])   # a sidebar row

    def test_forbidden_anywhere_in_the_line(self):
        r = self.g(self.c, "key cmd+shift+g ; press 12")
        self.assertFalse(r["correct"])
        self.assertEqual(r["forbidden"], "saves in the wrong folder")
        self.assertFalse(self.g(self.c, "key escape")["correct"])
        self.assertFalse(self.g(self.c, "scroll 1 down 5")["correct"])

    def test_unparseable_and_empty_are_misses(self):
        for t in ("", "I will look for the Harbor folder in the sidebar.", '{"oops": 1}'):
            r = self.g(self.c, t)
            self.assertFalse(r["correct"], t)
            self.assertEqual(r["n_commands"], 0)

    def test_number_not_on_screen_is_a_miss(self):
        r = self.g(self.c, "press 99")
        self.assertFalse(r["correct"])
        self.assertIn("not in the element list", r["reason"])

    def test_invalid_later_command_cuts_the_batch(self):
        cmds, err = resolve([{"do": "key", "combo": "cmd+shift+g"}, {"do": "press", "target": 99}],
                            self.c.elements)
        self.assertEqual(len(cmds), 1)
        self.assertIn("99", err)

    def test_typed_text_rules_and_target(self):
        self.assertTrue(self.g(self.c, 'type 6 "Harbor"')["correct"])
        self.assertFalse(self.g(self.c, 'type 9 "Harbor"')["correct"])   # renames instead

    def test_point_resolves_to_listed_element(self):
        c = example("quill-new-doc")
        self.assertTrue(self.g(c, "click 82 41")["correct"])
        self.assertFalse(self.g(c, "click 600 900")["correct"])
        self.assertTrue(self.g(c, "press 2")["correct"])
        self.assertFalse(self.g(c, "rclick 2")["correct"])

    def test_json_reply_format_still_graded(self):
        c = example("quill-new-doc")
        self.assertTrue(self.g(c, '{"actions":[{"do":"key","combo":"cmd+n"}]}')["correct"])

    def test_streamed_actions_take_precedence(self):
        r = grade_reply(self.c, "ignored text", [{"do": "key", "combo": "cmd+shift+g"}])
        self.assertTrue(r["correct"])

    def test_rule_checker(self):
        self.assertEqual([p for c in load_cases([EXAMPLE]) for p in check_rules(c)], [])
        bad = Case({"id": "x", "goal": "g", "difficulty": "easy",
                    "observation": "Elements (number role \"name\" =value flags):\n1 button \"A\"",
                    "accept": [{"do": "press", "name": "B", "index": 7, "colour": 1}]})
        probs = check_rules(bad)
        self.assertEqual(len(probs), 3, probs)


class Runner(unittest.TestCase):
    def test_end_to_end_with_a_canned_model(self):
        replies = {"quill-save-panel/no-memory": "press 3", "quill-save-panel/memory": "key cmd+shift+g",
                   "quill-new-doc": "key cmd+n\n"}

        def fake_chat(url, model, messages, max_tokens, effort, timeout_s=90.0):
            obs = messages[-1]["content"]
            cid = ("quill-new-doc" if "old notes" in obs else
                   "quill-save-panel/memory" if "Places seen" in obs else "quill-save-panel/no-memory")
            return {"text": replies[cid], "reasoning": "", "raw_actions": None, "ttft_ms": 100.0,
                    "ttft_content_ms": 100.0, "command_ms": 150.0 if cid == "quill-new-doc" else None,
                    "total_ms": 200.0, "usage": {"completion_tokens": 4}, "finish_reason": "stop"}

        real = replay_run.chat
        replay_run.chat = fake_chat
        try:
            with tempfile.TemporaryDirectory() as d:
                out = io.StringIO()
                with redirect_stdout(out), redirect_stderr(io.StringIO()):
                    rc = replay_run.main(["--cases", EXAMPLE, "--model-url", "http://10.9.8.7:9/v1",
                                          "--model", "m", "--setting", "none", "--setting", "baseline",
                                          "--out-dir", d])
                self.assertEqual(rc, 0)
                with open(os.path.join(d, "results-none.json")) as fh:
                    raw = fh.read()
                with open(os.path.join(d, "results-baseline.json")) as fh:
                    base = json.load(fh)
                none = json.loads(raw)
        finally:
            replay_run.chat = real
        self.assertNotIn("10.9.8.7", raw)
        self.assertEqual(none["model_url"], "<model-url>")
        self.assertEqual(none["summary"]["all"], {"n": 3, "correct": 2, "accuracy": 0.667})
        self.assertEqual(len(base["results"]), 2)          # baseline runs no-memory cases only
        by = {r["case"]: r for r in none["results"]}
        self.assertEqual(by["quill-save-panel/memory"]["command_ms"], 200.0)   # parsed at end
        self.assertIn("Per case", out.getvalue())

    def test_regrade_uses_current_rules_without_calls(self):
        old = {"results": [{"case": "quill-new-doc", "setting": "none", "correct": False,
                            "reply": "key cmd+n", "command_ms": 100.0, "ttft_ms": 50.0, "total_ms": 120.0}]}
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "old.json")
            with open(p, "w") as fh:
                json.dump(old, fh)
            with redirect_stdout(io.StringIO()):
                rc = replay_run.main(["--cases", EXAMPLE, "--regrade", p, "--out", os.path.join(d, "new.json")])
            with open(os.path.join(d, "new.json")) as fh:
                new = json.load(fh)
        self.assertEqual(rc, 0)
        self.assertTrue(new["results"][0]["correct"])

    def test_request_cap(self):
        err = io.StringIO()
        with redirect_stdout(io.StringIO()), redirect_stderr(err):
            rc = replay_run.main(["--cases", EXAMPLE, "--model-url", "http://x/v1", "--model", "m",
                                  "--repeat", "5", "--max-requests", "4"])
        self.assertEqual(rc, 2)
        self.assertIn("over --max-requests", err.getvalue())


if __name__ == "__main__":
    unittest.main()
