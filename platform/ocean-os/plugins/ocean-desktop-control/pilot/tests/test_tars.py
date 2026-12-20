"""UI-TARS style screen models: coordinate mapping, reply handling, and the
loop sending the right kind of request."""
import unittest

from pilot import tars
from pilot.actions import parse_uitars
from pilot.model import ModelClient
from pilot.tests.helpers import Harness, chunks, has_image


class ResizeTests(unittest.TestCase):
    def test_measured_sizes(self):
        # sizes observed on the serving build this was written against
        self.assertEqual(tars.smart_resize(1080, 1920), (924, 1680))
        self.assertEqual(tars.smart_resize(720, 1280), (728, 1288))
        h, w = tars.smart_resize(540, 960)          # small images are enlarged
        self.assertEqual((h % 28, w % 28), (0, 0))
        self.assertGreaterEqual(h * w, 1024 * 28 * 28)
        self.assertAlmostEqual(w / 960.0, 1.25, delta=0.02)

    def test_points_map_back_to_the_image_we_sent(self):
        # centre of the resized image is the centre of ours
        nx, ny = tars.to_normalised(840, 462, 1920, 1080)
        self.assertAlmostEqual(nx, 500.0, places=3)
        self.assertAlmostEqual(ny, 500.0, places=3)
        # reading the same numbers as pixels of the original would be 12% off
        self.assertNotAlmostEqual(840 / 1920.0 * 1000, nx, delta=40)
        self.assertEqual(tars.to_normalised(99999, -5, 1280, 720), (1000.0, 0.0))

    def test_convert_actions_touches_only_points(self):
        acts = parse_uitars("Thought: drag it.\nAction: drag(start_box='(1008,812)', end_box='(0,0)')")
        out = tars.convert_actions(acts, 1000, 800)
        self.assertEqual(out[0]["target"], {"x": 1000.0, "y": 1000.0})
        self.assertEqual(out[0]["to"], {"x": 0.0, "y": 0.0})
        keys = tars.convert_actions(parse_uitars("Action: hotkey(key='cmd s')"), 1000, 800)
        self.assertEqual(keys[0], {"do": "key", "combo": "cmd+s"})

    def test_style_detection(self):
        self.assertTrue(tars.is_tars("ui-tars-1.5:7b-q8"))
        self.assertFalse(tars.is_tars("some-other-vl-model"))
        self.assertTrue(tars.is_tars("anything", "tars"))
        self.assertFalse(tars.is_tars("ui-tars-1.5:7b-q8", "generic"))

    def test_thought(self):
        self.assertEqual(tars.thought_of("Thought: Click Save.\nAction: click(start_box='(1,2)')"),
                         "Click Save.")
        self.assertIsNone(tars.thought_of("Action: wait()"))


class LoopTests(unittest.TestCase):
    def setUp(self):
        self.h = None

    def tearDown(self):
        if self.h:
            self.h.close()

    def _harness(self, rule):
        h = Harness(rule, mode="vision")
        h.pilot.vision = ModelClient(h.model.url, "ui-tars-test", None, h.cfg.model_timeout_s,
                                     h.cfg.model_total_timeout_s, 300)
        self.h = h
        return h

    def test_screen_model_request_and_click_mapping(self):
        def rule(body, idx, srv):
            srv.state.setdefault("bodies", []).append(body)
            if idx == 0:
                # the fake screen is 1000x800, which the server would resize to 1008x812
                return chunks("Thought: Click the middle.\nAction: click(start_box='(504,406)')")
            return chunks("Thought: Done.\nAction: finished(content='clicked')")
        h = self._harness(rule)
        r = h.pilot.say("click the middle of the screen")
        done = h.wait_done(r["task_id"], timeout=15.0)
        self.assertTrue(done.get("ok"), done)
        b = h.model.state["bodies"][0]
        self.assertTrue(has_image(b))
        text = b["messages"][0]["content"][0]["text"]
        self.assertIn("You are a GUI agent", text)
        self.assertIn("click the middle of the screen", text)
        self.assertEqual(len(b["messages"]), 1)                 # its own single-turn format
        self.assertEqual(b["max_tokens"], h.cfg.tars_reply_tokens)
        self.assertNotIn("reasoning_effort", b)
        clicks = [x for x in h.input_log() if x["method"] == "click"]
        self.assertEqual(len(clicks), 1)
        self.assertAlmostEqual(clicks[0]["params"]["x"], 500.0, delta=1.0)
        self.assertAlmostEqual(clicks[0]["params"]["y"], 400.0, delta=1.0)

    def test_reply_without_an_action_is_not_executed(self):
        def rule(body, idx, srv):
            srv.state["n"] = idx + 1
            if idx < 2:
                return chunks("Thought: I am not sure what to do here.")
            return chunks("Thought: Give up.\nAction: call_user(content='What should I click?')")
        h = self._harness(rule)
        h.pilot.say("do the thing")
        h.wait_event(lambda e: e["event"] == "state" and e.get("detail") == "waiting for your answer",
                     timeout=15.0)
        self.assertEqual([x for x in h.input_log() if x["method"] in ("click", "key", "type")], [])


if __name__ == "__main__":
    unittest.main()
