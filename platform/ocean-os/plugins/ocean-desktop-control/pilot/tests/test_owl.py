"""GUI-Owl acting-model adapter (pilot/owl.py): prompt, messages, parsing and
conversion to the loop's raw actions. Offline: no model, no screen."""

import json
import unittest

from pilot import owl
from pilot.actions import InvalidAction, validate
from pilot.observe import Frame, Observation

IMG = "aW1hZ2U="


def ob(w=1280, h=720):
    o = Observation()
    o.app, o.window = {"name": "App", "bundle_id": "com.example.app"}, {"title": "Window"}
    o.frame = Frame(0, 0, w, h)
    return o


def turn(i, image=True):
    t = {"reply": 'Action: Step number %d.\n<tool_call>\n{"name": "computer_use", "arguments": '
                  '{"action": "left_click", "coordinate": [%d, 10]}}\n</tool_call>' % (i, i),
         "action": "Step number %d." % i}
    if image:
        t["image"] = "img%d" % i
    return t


def wrap(args, name="computer_use"):
    return "Action: Do it.\n<tool_call>\n%s\n</tool_call>" % json.dumps({"name": name, "arguments": args})


class SelectionTest(unittest.TestCase):
    def test_is_owl(self):
        self.assertTrue(owl.is_owl("desk-guiowl-8b"))
        self.assertTrue(owl.is_owl("mPLUG/GUI-Owl-1.5-8B-Instruct"))
        self.assertTrue(owl.is_owl("anything", "owl"))
        self.assertTrue(owl.is_owl(None, "guiowl"))
        self.assertFalse(owl.is_owl("qwen3-vl-8b"))
        self.assertFalse(owl.is_owl("ui-tars-1.5-7b"))
        self.assertFalse(owl.is_owl("desk-guiowl-8b", "generic"))
        self.assertFalse(owl.is_owl("desk-guiowl-8b", "tars"))

    def test_request_extras(self):
        ex = owl.request_extras()
        self.assertEqual(ex["temperature"], 0)
        self.assertEqual(ex["top_p"], 0.9)
        self.assertGreaterEqual(ex["max_tokens"], 256)
        self.assertNotIn("tools", ex)


class SystemPromptTest(unittest.TestCase):
    def test_schema_in_prompt(self):
        s = owl.SYSTEM
        self.assertTrue(s.startswith("# Tools\n"))
        self.assertIn("<tools>\n{\"type\": \"function\", \"function\": {\"name\": \"computer_use\"", s)
        self.assertIn("</tools>", s)
        self.assertIn("The screen's resolution is 1000x1000.", s)
        for a in owl.ACTIONS:
            self.assertIn('"%s"' % a, s)
        self.assertIn("Positive values scroll up, negative values scroll down.", s)
        self.assertIn("1) Action: a short imperative describing what to do in the UI.", s)
        self.assertTrue(s.endswith("- If finishing, use action=terminate in the tool call."))


class MessagesTest(unittest.TestCase):
    def check_common(self, msgs):
        self.assertEqual(msgs[0], {"role": "system", "content": owl.SYSTEM})
        for m in msgs:
            self.assertNotIn("tools", m)
            self.assertIn(m["role"], ("system", "user", "assistant"))
        last = msgs[-1]
        self.assertEqual(last["role"], "user")
        self.assertEqual(last["content"][-1],
                         {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64," + IMG}})
        first_user = msgs[1]
        self.assertEqual(first_user["role"], "user")
        self.assertEqual(first_user["content"][0]["type"], "text")
        text = first_user["content"][0]["text"]
        self.assertTrue(text.startswith("Please generate the next move according to the UI screenshot, "
                                        "instruction and previous actions.\n\nInstruction: Rename the file"
                                        "\n\nPrevious actions:\n"))
        # only the first user message carries text
        for m in msgs[2:]:
            if m["role"] == "user":
                self.assertEqual([p["type"] for p in m["content"]], ["image_url"])
        return text

    def test_no_history(self):
        msgs = owl.messages("Rename the file", [], IMG)
        self.assertEqual(len(msgs), 2)
        text = self.check_common(msgs)
        self.assertTrue(text.endswith("Previous actions:\nNone"))
        self.assertEqual([p["type"] for p in msgs[1]["content"]], ["text", "image_url"])

    def test_two_turns_all_replayed(self):
        h = [turn(1), turn(2)]
        msgs = owl.messages("Rename the file", h, IMG, max_image_turns=3)
        text = self.check_common(msgs)
        self.assertIn("Previous actions:\nNone", text)
        self.assertEqual([m["role"] for m in msgs],
                         ["system", "user", "assistant", "user", "assistant", "user"])
        self.assertEqual(msgs[1]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,img1")
        self.assertEqual(msgs[2]["content"], h[0]["reply"])
        self.assertEqual(msgs[3]["content"][0]["image_url"]["url"], "data:image/jpeg;base64,img2")
        self.assertEqual(msgs[4]["content"], h[1]["reply"])

    def test_six_turns_window_of_three(self):
        h = [turn(i) for i in range(1, 7)]
        msgs = owl.messages("Rename the file", h, IMG, note="Your last click changed nothing.",
                            guides=["Rename: select the file, press return.", "Then type the name."])
        text = self.check_common(msgs)
        self.assertIn("Previous actions:\nStep 1: Step number 1.\nStep 2: Step number 2.\n"
                      "Step 3: Step number 3.", text)
        self.assertNotIn("Step 4:", text)
        # note and guides come after the step lines, each under its own heading
        self.assertIn("Step 3: Step number 3.\n\nNote from the controller:\nYour last click changed nothing."
                      "\n\nHelp for this task:\nRename: select the file, press return.\nThen type the name.",
                      text)
        self.assertEqual([m["role"] for m in msgs],
                         ["system"] + ["user", "assistant"] * 3 + ["user"])
        urls = [m["content"][-1]["image_url"]["url"] for m in msgs if m["role"] == "user"]
        self.assertEqual(urls, ["data:image/jpeg;base64,img4", "data:image/jpeg;base64,img5",
                                "data:image/jpeg;base64,img6", "data:image/jpeg;base64," + IMG])
        self.assertEqual(msgs[6]["content"], h[5]["reply"])

    def test_turn_without_image_is_a_step_line(self):
        h = [turn(1), turn(2, image=False), turn(3)]
        msgs = owl.messages("Rename the file", h, IMG, max_image_turns=3)
        text = self.check_common(msgs)
        self.assertIn("Step 1: Step number 1.\nStep 2: Step number 2.", text)
        self.assertEqual(len(msgs), 4)

    def test_zero_window(self):
        msgs = owl.messages("Rename the file", [turn(1), turn(2)], IMG, max_image_turns=0)
        self.assertEqual(len(msgs), 2)
        self.assertIn("Step 2: Step number 2.", self.check_common(msgs))

    def test_action_from_reply_when_missing(self):
        t = turn(1)
        del t["action"]
        msgs = owl.messages("Rename the file", [t], IMG, max_image_turns=0)
        self.assertIn("Step 1: Step number 1.", msgs[1]["content"][0]["text"])


class ParseTest(unittest.TestCase):
    def test_well_formed(self):
        say, calls = owl.parse('Action: Click the Wi-Fi icon in the menu bar.\n<tool_call>\n'
                               '{"name": "computer_use", "arguments": {"action": "left_click", '
                               '"coordinate": [912, 14]}}\n</tool_call>')
        self.assertEqual(say, "Click the Wi-Fi icon in the menu bar.")
        self.assertEqual(calls, [{"action": "left_click", "coordinate": [912, 14]}])

    def test_single_quotes(self):
        say, calls = owl.parse("Action: Type it.\n<tool_call>\n{'name': 'computer_use', 'arguments': "
                               "{'action': 'type', 'text': 'hello'}}\n</tool_call>")
        self.assertEqual(calls, [{"action": "type", "text": "hello"}])

    def test_python_and_json_words(self):
        _, calls = owl.parse("<tool_call>{'name': 'computer_use', 'arguments': {'action': 'wait', "
                             "'time': 1, 'x': null, 'ok': true}}</tool_call>")
        self.assertEqual(calls[0]["action"], "wait")

    def test_unclosed(self):
        say, calls = owl.parse('Action: Press return.\n<tool_call>\n{"name": "computer_use", '
                               '"arguments": {"action": "key", "keys": ["enter"]}}')
        self.assertEqual(say, "Press return.")
        self.assertEqual(calls, [{"action": "key", "keys": ["enter"]}])

    def test_cut_off_braces(self):
        _, calls = owl.parse('<tool_call>\n{"name": "computer_use", "arguments": {"action": "key", '
                             '"keys": ["enter"]')
        self.assertEqual(calls[0]["keys"], ["enter"])

    def test_aliases_and_flat(self):
        _, calls = owl.parse('<tool_call>{"name": "computer_use", "arguments": {"action": "click", '
                             '"coordinate": "[10, 20]"}}</tool_call>')
        self.assertEqual(calls[0]["action"], "left_click")
        _, calls = owl.parse('<tool_call>{"action": "hotkey", "keys": "ctrl+c"}</tool_call>')
        self.assertEqual(calls, [{"action": "key", "keys": "ctrl+c"}])
        _, calls = owl.parse('<tool_call>{"name": "drag", "arguments": {"coordinate": [5, 5]}}</tool_call>')
        self.assertEqual(calls[0]["action"], "left_click_drag")
        _, calls = owl.parse('<tool_call>{"name": "computer_use", "arguments": {"action": "done"}}</tool_call>')
        self.assertEqual(calls[0]["action"], "terminate")
        _, calls = owl.parse('<tool_call>{"name": "computer_use", "arguments": {"action": "right click", '
                             '"coordinate": [1, 2]}}</tool_call>')
        self.assertEqual(calls[0]["action"], "right_click")
        _, calls = owl.parse('<tool_call>{"name": "computer_double_click", "arguments": '
                             '{"coordinate": [1, 2]}}</tool_call>')
        self.assertEqual(calls[0]["action"], "double_click")

    def test_arguments_as_string(self):
        _, calls = owl.parse('<tool_call>{"name": "computer_use", "arguments": '
                             '"{\\"action\\": \\"left_click\\", \\"coordinate\\": [1, 2]}"}</tool_call>')
        self.assertEqual(calls[0], {"action": "left_click", "coordinate": [1, 2]})

    def test_bare_object_and_think(self):
        say, calls = owl.parse('<think>hmm</think>Action: Wait.\n{"name": "computer_use", "arguments": '
                               '{"action": "wait", "time": 2}}')
        self.assertEqual(say, "Wait.")
        self.assertEqual(calls[0]["action"], "wait")

    def test_fenced_block(self):
        _, calls = owl.parse('<tool_call>\n```json\n{"name": "computer_use", "arguments": '
                             '{"action": "wait"}}\n```\n</tool_call>')
        self.assertEqual(calls[0]["action"], "wait")

    def test_garbage(self):
        for bad in ("", "   ", "I will click the button.", "Action: Click it.\n<tool_call>not json</tool_call>",
                    '<tool_call>{"name": "computer_use", "arguments": {"coordinate": [1, 2]}}</tool_call>',
                    "<tool_call>[1, 2]</tool_call>"):
            with self.assertRaises(InvalidAction):
                owl.parse(bad)

    def test_several_blocks_in_order(self):
        _, calls = owl.parse(wrap({"action": "mouse_move", "coordinate": [1, 2]}) + "\n" +
                             wrap({"action": "left_click_drag", "coordinate": [3, 4]}))
        self.assertEqual([c["action"] for c in calls], ["mouse_move", "left_click_drag"])


class ConvertTest(unittest.TestCase):
    W, H = 1280, 720

    def conv(self, args, pointer=None, say=None):
        out = owl.convert([args], self.W, self.H, pointer, say)
        self.assertEqual(len(out), 1)
        return out[0]

    def valid(self, raw):
        return validate(raw, ob(self.W, self.H))

    def test_clicks(self):
        for act, do in (("left_click", "click"), ("middle_click", "click"), ("double_click", "double_click"),
                        ("triple_click", "double_click"), ("right_click", "right_click")):
            raw = self.conv({"action": act, "coordinate": [500, 250]})
            self.assertEqual(raw, {"do": do, "target": {"x": 500.0, "y": 250.0}})
            a = self.valid(raw)
            self.assertEqual((a.do, a.point), (do, (500.0, 250.0)))

    def test_coordinate_shapes(self):
        for c in ([10, 20], (10, 20), "[10, 20]", "(10,20)", "10, 20", [[10, 20]], {"x": 10, "y": 20}):
            self.assertEqual(self.conv({"action": "left_click", "coordinate": c})["target"],
                             {"x": 10.0, "y": 20.0}, c)

    def test_corners(self):
        raw = self.conv({"action": "left_click", "coordinate": [0, 0]})
        self.assertEqual(raw["target"], {"x": 0.0, "y": 0.0})
        raw = self.conv({"action": "left_click", "coordinate": [1000, 1000]})
        t = raw["target"]
        # 1000 is the last pixel, not one past the edge
        self.assertEqual(t, {"x": round(1000.0 * 1279 / 1280, 1), "y": round(1000.0 * 719 / 720, 1)})
        a = self.valid(raw)
        sx, sy = ob(self.W, self.H).frame.to_screen(*a.point)
        self.assertLess(sx, self.W)
        self.assertLess(sy, self.H)
        self.assertGreaterEqual(sx, self.W - 1.1)
        self.assertGreaterEqual(sy, self.H - 1.1)
        raw = self.conv({"action": "left_click", "coordinate": [1200, -5]})
        self.assertEqual(raw["target"]["y"], 0.0)
        self.assertLessEqual(raw["target"]["x"], 1000.0)
        self.valid(raw)

    def test_click_without_coordinate(self):
        self.assertEqual(self.conv({"action": "left_click"}, pointer=(40, 50))["target"], {"x": 40.0, "y": 50.0})
        raw = self.conv({"action": "left_click"})
        self.assertEqual(raw["do"], "_rejected")
        with self.assertRaises(InvalidAction):
            self.valid(raw)

    def test_mouse_move(self):
        raw = self.conv({"action": "mouse_move", "coordinate": [300, 400]})
        self.assertEqual(raw["do"], "wait")
        self.valid(raw)
        self.assertEqual(owl.pointer_after([{"action": "mouse_move", "coordinate": [300, 400]}]), (300.0, 400.0))

    def test_drag_known_pointer(self):
        raw = self.conv({"action": "left_click_drag", "coordinate": [700, 600]}, pointer=(100, 200))
        self.assertEqual(raw, {"do": "drag", "target": {"x": 100.0, "y": 200.0}, "to": {"x": 700.0, "y": 600.0}})
        a = self.valid(raw)
        self.assertEqual((a.point, a.to), ((100.0, 200.0), (700.0, 600.0)))

    def test_drag_unknown_pointer(self):
        raw = self.conv({"action": "left_click_drag", "coordinate": [700, 600]})
        self.assertEqual(raw["do"], "_rejected")
        self.assertIn("pointer", raw["why"])
        with self.assertRaises(InvalidAction) as cm:
            self.valid(raw)
        self.assertIn("mouse_move", str(cm.exception))

    def test_move_then_drag_in_one_reply(self):
        out = owl.convert([{"action": "mouse_move", "coordinate": [10, 20]},
                           {"action": "left_click_drag", "coordinate": [30, 40]}], self.W, self.H)
        self.assertEqual(out[1], {"do": "drag", "target": {"x": 10.0, "y": 20.0}, "to": {"x": 30.0, "y": 40.0}})
        self.assertEqual(owl.pointer_after([{"action": "left_click", "coordinate": [1, 2]},
                                            {"action": "type", "text": "x"}], None), (1.0, 2.0))
        self.assertIsNone(owl.pointer_after([{"action": "key", "keys": ["a"]}], None))

    def test_type(self):
        raw = self.conv({"action": "type", "text": "hello\n"})
        self.assertEqual(raw, {"do": "type", "text": "hello\n"})
        self.assertEqual(self.valid(raw).text, "hello\n")
        self.assertEqual(self.conv({"action": "type", "text": ""})["do"], "_rejected")

    def test_keys(self):
        cases = [
            (["enter"], "return"), (["Return"], "return"), (["esc"], "escape"), (["tab"], "tab"),
            (["backspace"], "delete"), (["delete"], "forward_delete"), (["arrowleft"], "left"),
            (["pgdn"], "pagedown"), (["space"], "space"), (["F5"], "f5"),
            (["command", "c"], "cmd+c"), (["win", "space"], "cmd+space"), (["option", "left"], "alt+left"),
            ("cmd+shift+4", "cmd+shift+4"), ("alt tab", "alt+tab"), ("keys=['ctrl'", "ctrl"),
            (["ctrl+c"], "cmd+c"), (["'ctrl'", "'v']"], "cmd+v"),
        ]
        for keys, want in cases:
            raw = self.conv({"action": "key", "keys": keys})
            self.assertEqual(raw, {"do": "key", "combo": want}, keys)
            if want != "ctrl":
                self.assertEqual(self.valid(raw).combo, want, keys)
        self.assertEqual(self.conv({"action": "key", "keys": []})["do"], "_rejected")

    def test_ctrl_to_cmd_table(self):
        self.assertEqual(owl.CTRL_TO_CMD, frozenset("acvxzsfnowqtp"))
        for k in "acvxzsfnowqtp":
            self.assertEqual(owl.combo_of(["ctrl", k]), "cmd+" + k)
            self.assertEqual(owl.combo_of(["ctrl", "shift", k]), "cmd+shift+" + k)
            self.assertEqual(owl.combo_of(["shift", "ctrl", k.upper()]), "shift+cmd+" + k)
            self.valid({"do": "key", "combo": owl.combo_of(["ctrl", "shift", k])})
        # other ctrl combinations stay as written
        for keys, want in ((["ctrl", "tab"], "ctrl+tab"), (["ctrl", "b"], "ctrl+b"),
                           (["ctrl", "alt", "c"], "ctrl+alt+c"), (["ctrl", "left"], "ctrl+left"),
                           (["ctrl"], "ctrl"), (["cmd", "c"], "cmd+c")):
            self.assertEqual(owl.combo_of(keys), want)

    def test_scroll_signs(self):
        up = self.conv({"action": "scroll", "pixels": 5})
        self.assertEqual(up, {"do": "scroll", "dx": 0, "dy": -5})
        down = self.conv({"action": "scroll", "pixels": -3, "coordinate": [500, 500]})
        self.assertEqual(down, {"do": "scroll", "dx": 0, "dy": 3, "target": {"x": 500.0, "y": 500.0}})
        a = self.valid(down)
        self.assertEqual((a.dx, a.dy, a.point), (0, 3, (500.0, 500.0)))
        self.assertEqual(self.conv({"action": "scroll", "pixels": "-2"})["dy"], 2)
        self.assertEqual(self.conv({"action": "scroll", "pixels": -500})["dy"], 50)
        self.assertEqual(self.conv({"action": "scroll"})["dy"], 5)
        left = self.conv({"action": "hscroll", "pixels": 4})
        self.assertEqual(left, {"do": "scroll", "dx": -4, "dy": 0})
        right = self.conv({"action": "hscroll", "pixels": -4})
        self.assertEqual((right["dx"], right["dy"]), (4, 0))
        self.assertEqual(self.valid(left).dx, -4)

    def test_wait(self):
        self.assertEqual(self.conv({"action": "wait", "time": 1.5}), {"do": "wait", "ms": 1500})
        self.assertEqual(self.conv({"action": "wait"}), {"do": "wait", "ms": 2000})
        self.assertEqual(self.valid(self.conv({"action": "wait", "time": 30})).ms, 5000)

    def test_terminate(self):
        raw = self.conv({"action": "terminate", "status": "success"}, say="The file is renamed.")
        self.assertEqual(raw, {"do": "done", "summary": "The file is renamed."})
        self.assertEqual(self.valid(raw).do, "done")
        self.assertEqual(self.conv({"action": "terminate"}), {"do": "done", "summary": "Done."})
        raw = self.conv({"action": "terminate", "status": "failure"}, say="The file is locked.")
        self.assertEqual(raw["do"], "ask")
        self.assertIn("The file is locked", raw["question"])
        self.assertEqual(self.valid(raw).do, "ask")
        self.assertEqual(self.conv({"action": "terminate", "status": "failure"})["do"], "ask")

    def test_answer_and_interact(self):
        raw = self.conv({"action": "answer", "text": "There are 3 files."}, say="Answer.")
        self.assertEqual(raw, {"do": "done", "summary": "There are 3 files."})
        self.assertEqual(self.valid(raw).summary, "There are 3 files.")
        raw = self.conv({"action": "interact", "text": "Please enter your password."})
        self.assertEqual(raw, {"do": "ask", "question": "Please enter your password."})
        self.assertEqual(self.valid(raw).question, "Please enter your password.")
        self.assertEqual(self.conv({"action": "interact"}, say="Need help.")["question"], "Need help.")

    def test_unknown_action(self):
        raw = self.conv({"action": "zoom_in"})
        self.assertEqual(raw["do"], "_rejected")
        with self.assertRaises(InvalidAction):
            self.valid(raw)

    def test_end_to_end(self):
        say, calls = owl.parse("Action: Copy the selection.\n<tool_call>\n{'name': 'computer_use', "
                               "'arguments': {'action': 'key', 'keys': ['ctrl', 'c']}}")
        out = owl.convert(calls, self.W, self.H, None, say)
        self.assertEqual(out, [{"do": "key", "combo": "cmd+c"}])
        self.assertEqual(self.valid(out[0]).combo, "cmd+c")


if __name__ == "__main__":
    unittest.main()
