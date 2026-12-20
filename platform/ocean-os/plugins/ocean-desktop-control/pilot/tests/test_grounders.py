"""Grounder prompts, reply parsers and coordinate maths (offline: synthetic
replies, no model, no network)."""
import json
import unittest

from pilot import grounders, tars


class Norm1000Tests(unittest.TestCase):
    def test_norm1000_maps_to_sent_pixels(self):
        p = grounders.from_norm1000(500, 250, 1280, 720)
        self.assertAlmostEqual(p.x, 640.0)
        self.assertAlmostEqual(p.y, 180.0)
        self.assertEqual((p.seen_w, p.seen_h), (1000, 1000))

    def test_norm1000_clamps(self):
        p = grounders.from_norm1000(1200, -4, 1280, 720)
        self.assertEqual((p.x, p.y), (1280.0, 0.0))

    def test_pixels_of_a_resized_image(self):
        # the model saw 1288x728 (UI-TARS rule); its centre is our centre
        p = grounders.from_pixels(644, 364, 1280, 720, 1288, 728)
        self.assertAlmostEqual(p.x, 640.0, places=3)
        self.assertAlmostEqual(p.y, 360.0, places=3)


class QwenTests(unittest.TestCase):
    def test_point_2d(self):
        p = grounders.qwen_parse('```json\n{"point_2d": [250, 500]}\n```', 1280, 720)
        self.assertAlmostEqual(p.x, 320.0)
        self.assertAlmostEqual(p.y, 360.0)
        self.assertEqual(p.raw, [250.0, 500.0])

    def test_list_wrapped_and_label(self):
        p = grounders.qwen_parse('[{"point_2d": [100, 900], "label": "Save"}]', 1000, 1000)
        self.assertEqual((p.x, p.y), (100.0, 900.0))

    def test_bbox_gives_its_centre(self):
        p = grounders.qwen_parse('{"bbox_2d": [100, 200, 300, 400]}', 1000, 1000)
        self.assertEqual((p.x, p.y), (200.0, 300.0))

    def test_thinking_is_dropped(self):
        txt = '<think>maybe {"point_2d": [1, 1]}</think>\n{"point_2d": [600, 400]}'
        p = grounders.qwen_parse(txt, 1000, 1000)
        self.assertEqual((p.x, p.y), (600.0, 400.0))

    def test_open_think_closed_by_template(self):
        p = grounders.qwen_parse('the button is top right</think>{"x": 900, "y": 50}', 2000, 1000)
        self.assertEqual((p.x, p.y), (1800.0, 50.0))

    def test_pixels_mode(self):
        p = grounders.qwen_parse('(640, 360)', 1280, 720, coords="pixels")
        self.assertEqual((p.x, p.y), (640.0, 360.0))
        self.assertEqual((p.nx, p.ny), (500.0, 500.0))
        q = grounders.qwen_parse('(640, 360)', 1280, 720, coords="pixels", seen=(2560, 1440))
        self.assertEqual((q.x, q.y), (320.0, 180.0))

    def test_unreadable(self):
        self.assertIsNone(grounders.qwen_parse("I cannot find it.", 1280, 720))
        self.assertIsNone(grounders.qwen_parse("", 1280, 720))

    def test_messages_carry_image_and_target(self):
        m = grounders.build_messages("qwen", 'the "Save" button', "QUJD", "json")
        self.assertEqual(len(m), 1)
        parts = m[0]["content"]
        self.assertTrue(parts[0]["image_url"]["url"].startswith("data:image/jpeg;base64,QUJD"))
        self.assertIn('the "Save" button', parts[1]["text"])
        self.assertIn("0-1000", parts[1]["text"])


class Holo2Tests(unittest.TestCase):
    def test_cookbook_reply(self):
        p = grounders.holo2_parse('{"x":311,"y":213}', 1280, 720)
        self.assertAlmostEqual(p.x, 398.08)
        self.assertAlmostEqual(p.y, 153.36)

    def test_prompt_matches_cookbook_shape(self):
        m = grounders.holo2_messages("the Save button", "QUJD")
        parts = m[0]["content"]
        self.assertEqual(parts[0]["type"], "image_url")       # image first, then text
        self.assertTrue(parts[1]["text"].startswith("Localize an element on the GUI image"))
        self.assertTrue(parts[1]["text"].endswith("Your target is:\nthe Save button"))
        self.assertIn("'title': 'ClickCoordinates'", parts[1]["text"])

    def test_spaces_and_fence(self):
        p = grounders.holo2_parse('```json\n{ "x": 10, "y": 990 }\n```', 1000, 1000)
        self.assertEqual((p.x, p.y), (10.0, 990.0))


class GuiOwlTests(unittest.TestCase):
    def test_tool_call(self):
        txt = ('<tool_call>\n{"name": "computer_use", "arguments": {"action": "left_click", '
               '"coordinate": [250, 750]}}\n</tool_call>')
        p = grounders.guiowl_parse(txt, 1280, 720)
        self.assertEqual((p.x, p.y), (320.0, 540.0))

    def test_last_pair_wins_and_parens_first(self):
        txt = 'Move to [1, 1] then click (500, 500) or rather (100, 200)'
        p = grounders.guiowl_parse(txt, 1000, 1000)
        self.assertEqual((p.x, p.y), (100.0, 200.0))

    def test_system_prompt_is_valid_tool_json(self):
        sysmsg = grounders.guiowl_messages("t", "QUJD")[0]
        self.assertEqual(sysmsg["role"], "system")
        body = sysmsg["content"].split("<tools>\n")[1].split("\n</tools>")[0]
        tool = json.loads(body)
        self.assertEqual(tool["function"]["name"], "computer_use")
        self.assertIn("1000x1000", tool["function"]["description"])

    def test_nothing(self):
        self.assertIsNone(grounders.guiowl_parse("terminate: not found", 100, 100))


class TarsTests(unittest.TestCase):
    def test_delegates_to_tars_resize(self):
        h, w = tars.smart_resize(720, 1280)
        txt = "Thought: Save.\nAction: click(start_box='(%d,%d)')" % (w // 2, h // 2)
        p = grounders.tars_parse(txt, 1280, 720)
        self.assertAlmostEqual(p.x, 640.0, places=3)
        self.assertAlmostEqual(p.y, 360.0, places=3)
        self.assertEqual((p.seen_w, p.seen_h), (w, h))

    def test_no_click(self):
        self.assertIsNone(grounders.tars_parse("Action: wait()", 1280, 720))

    def test_messages_use_tars_template(self):
        m = grounders.build_messages("tars", "the Save button", "QUJD")
        self.assertIn("Click the Save button.", m[0]["content"][0]["text"])


class DispatchTests(unittest.TestCase):
    def test_every_family_round_trips(self):
        replies = {"qwen": '{"point_2d": [500, 500]}', "holo2": '{"x": 500, "y": 500}',
                   "guiowl": '{"coordinate": [500, 500]}',
                   "tars": "Action: click(start_box='(644,364)')"}
        for fam in grounders.FAMILIES:
            self.assertTrue(grounders.build_messages(fam, "x", "QUJD"))
            p = grounders.parse(fam, replies[fam], 1280, 720)
            self.assertAlmostEqual(p.x, 640.0, delta=0.5, msg=fam)
            self.assertAlmostEqual(p.y, 360.0, delta=0.5, msg=fam)
            self.assertIn("temperature", grounders.request_extras(fam))

    def test_unknown_family(self):
        with self.assertRaises(ValueError):
            grounders.build_messages("nope", "x", "QUJD")
        with self.assertRaises(ValueError):
            grounders.parse("nope", "", 1, 1)


if __name__ == "__main__":
    unittest.main()
