"""The loop driven by a GUI-Owl acting model: its own request layout, its
tool calls turned into checked actions, its earlier steps replayed."""
import json
import unittest

from pilot import owl
from pilot.model import ModelClient
from pilot.tests.helpers import Harness, chunks, has_image


def call(action, **args):
    args["action"] = action
    return '<tool_call>\n{"name": "computer_use", "arguments": %s}\n</tool_call>' % json.dumps(args)


class OwlLoop(unittest.TestCase):
    def setUp(self):
        self.h = None

    def tearDown(self):
        if self.h:
            self.h.close()

    def _harness(self, rule, **over):
        h = Harness(rule, mode="vision", vision_style="owl", **over)
        h.pilot.vision = ModelClient(h.model.url, "screen-agent-test", None, h.cfg.model_timeout_s,
                                     h.cfg.model_total_timeout_s, 300)
        self.h = h
        return h

    def test_request_layout_click_mapping_and_history(self):
        def rule(body, idx, srv):
            srv.state.setdefault("bodies", []).append(body)
            if idx == 0:
                return chunks("Action: Click the middle of the screen.\n" + call("left_click", coordinate=[500, 500]))
            if idx == 1:
                return chunks("Action: Type the word.\n" + call("type", text="hello"))
            return chunks("Action: The word is typed.\n" + call("terminate", status="success"))
        h = self._harness(rule)
        r = h.pilot.say("click the middle and type hello")
        done = h.wait_done(r["task_id"], timeout=15.0)
        self.assertTrue(done.get("ok"), done)
        bodies = h.model.state["bodies"]
        b0 = bodies[0]
        self.assertNotIn("tools", b0)                      # the schema is text in the system prompt
        self.assertNotIn("reasoning_effort", b0)
        self.assertEqual(b0["messages"][0], {"role": "system", "content": owl.SYSTEM})
        self.assertEqual(b0["max_tokens"], owl.request_extras()["max_tokens"])
        self.assertEqual(b0["top_p"], 0.9)
        self.assertTrue(has_image(b0))
        first = b0["messages"][1]["content"][0]["text"]
        self.assertTrue(first.startswith("Please generate the next move"))
        self.assertIn("click the middle and type hello", first)
        # the fake screen is 1000x800 points: 500,500 of 1000 is its centre
        clicks = [x for x in h.input_log() if x["method"] == "click"]
        self.assertEqual(len(clicks), 1)
        self.assertAlmostEqual(clicks[0]["params"]["x"], 500.0, delta=1.5)
        self.assertAlmostEqual(clicks[0]["params"]["y"], 400.0, delta=1.5)
        self.assertEqual([x["params"]["text"] for x in h.input_log() if x["method"] == "type"], ["hello"])
        # the second request replays the first step: its picture, then its own reply
        roles = [m["role"] for m in bodies[1]["messages"]]
        self.assertEqual(roles, ["system", "user", "assistant", "user"])
        self.assertIn("left_click", bodies[1]["messages"][2]["content"])

    def test_older_steps_become_lines_and_pictures_are_dropped(self):
        def rule(body, idx, srv):
            srv.state.setdefault("bodies", []).append(body)
            if idx < 4:
                pts = [(200, 200), (400, 300), (600, 500), (800, 700)][idx]
                return chunks("Action: Step %d here.\n" % (idx + 1) + call("left_click", coordinate=list(pts)))
            return chunks("Action: Finished.\n" + call("terminate", status="success"))
        h = self._harness(rule, owl_image_turns=1)
        r = h.pilot.say("click the four corners in turn")
        h.wait_done(r["task_id"], timeout=20.0)
        last = h.model.state["bodies"][4]
        self.assertEqual([m["role"] for m in last["messages"]], ["system", "user", "assistant", "user"])
        text = last["messages"][1]["content"][0]["text"]
        for k in (1, 2, 3):
            self.assertIn("Step %d: Step %d here." % (k, k), text)
        self.assertNotIn("Step 4:", text)                   # the fourth is replayed with its picture
        # only the newest replayed turn still carries its picture in the request
        pics = sum(1 for m in last["messages"] if isinstance(m["content"], list)
                   for part in m["content"] if part.get("type") == "image_url")
        self.assertEqual(pics, 2)

    def test_ctrl_shortcut_becomes_cmd_and_a_drag_starts_where_it_moved(self):
        def rule(body, idx, srv):
            if idx == 0:
                return chunks("Action: Copy.\n" + call("key", keys=["ctrl", "c"]))
            if idx == 1:
                return chunks("Action: Move to the corner of the area.\n" + call("mouse_move", coordinate=[100, 100]))
            if idx == 2:
                return chunks("Action: Drag across the area.\n" + call("left_click_drag", coordinate=[300, 250]))
            return chunks("Action: Done.\n" + call("terminate", status="success"))
        h = self._harness(rule)
        r = h.pilot.say("copy, then drag across the area")
        h.wait_done(r["task_id"], timeout=20.0)
        keys = [x["params"] for x in h.input_log() if x["method"] == "key"]
        self.assertTrue(keys and "cmd" in json.dumps(keys[0]).lower(), keys)
        drags = [x["params"] for x in h.input_log() if x["method"] == "drag"]
        self.assertEqual(len(drags), 1, h.input_log())
        flat = json.dumps(drags[0])
        self.assertIn("100", flat)                           # from 100,100 of 1000 on a 1000x800 screen

    def test_a_reply_with_no_call_runs_nothing(self):
        def rule(body, idx, srv):
            if idx < 2:
                return chunks("I am not sure what to do here.")
            return chunks("Action: Ask.\n" + call("interact", text="What should I click?"))
        h = self._harness(rule)
        h.pilot.say("do the thing")
        h.wait_event(lambda e: e["event"] == "state" and e.get("detail") == "waiting for your answer",
                     timeout=15.0)
        self.assertEqual([x for x in h.input_log() if x["method"] in ("click", "key", "type", "drag")], [])


if __name__ == "__main__":
    unittest.main()
