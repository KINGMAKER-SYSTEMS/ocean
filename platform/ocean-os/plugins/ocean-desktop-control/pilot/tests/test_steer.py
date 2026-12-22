"""Talking to it while it works: one flow, not a new request each time."""

import json
import time
import unittest

from pilot.tests.helpers import Harness, chunks, goal_text


def side(body):
    text = json.dumps(body)
    return "steer" if "go on talking" in text else ("for_me" if "always open. Who were they for" in text else None)


class Steering(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def _start(self, mode, goal, replies, steer_after=0.0, for_me="assistant"):
        self.plans = []

        def rule(body, idx, srv):
            k = side(body)
            if k == "steer":
                return {"delay": steer_after, "chunks": chunks(json.dumps({"mode": mode, "goal": goal}))}
            if k == "for_me":
                return chunks(for_me)
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            self.plans.append(goal_text(body))
            return {"delay": 0.25, "chunks": chunks(replies[min(n, len(replies)) - 1])}
        self.h = h = Harness(rule, steer=True)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        return h

    def test_an_addition_does_not_stop_what_it_is_doing(self):
        """And a "done" that was on its way when it was said is not the end."""
        plans = []

        def rule(body, idx, srv):
            k = side(body)
            if k:
                return chunks("assistant" if k == "for_me" else json.dumps({"mode": "add", "goal": "copy the note and make it bold"}))
            goal = goal_text(body)
            plans.append("bold" in goal)
            seen = sum(plans)
            line = ('key cmd+b' if seen == 1 else 'done "Copied and bold."') if plans[-1] else \
                ("key cmd+c" if len(plans) == 1 else 'done "Copied."')
            return {"delay": 0.3, "chunks": chunks(line)}
        self.h = h = Harness(rule, steer=True)
        h.fake("_fake.front", {"app": "Editor", "focus": "text"})
        r = h.pilot.say("copy the note", "voice")
        while len(plans) < 2:
            time.sleep(0.01)
        h.pilot.say("and make it bold", "voice")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertEqual((done["ok"], done["summary"]), (True, "Copied and bold."))
        self.assertEqual([e for e in h.events if e["event"] == "interrupted"], [])
        self.assertEqual([x["params"]["combo"] for x in h.input_log() if x["method"] == "key"], ["cmd+c", "cmd+b"])

    def test_talk_in_the_room_changes_nothing(self):
        h = self._start("aside", "x", ["key cmd+c", 'done "Copied."'])
        r = h.pilot.say("copy the note", "voice")
        time.sleep(0.2)
        h.pilot.say("Eric come here", "voice")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertEqual((done["ok"], done["summary"]), (True, "Copied."))
        self.assertFalse(any("Eric" in p for p in self.plans))

    def test_a_change_halts_it_and_goes_on_as_the_same_task(self):
        h = self._start("change", "copy the title", ["key cmd+c", "key cmd+left", 'done "Copied the title."'])
        r = h.pilot.say("copy the note", "voice")
        time.sleep(0.2)
        h.pilot.say("the title instead", "voice")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertTrue(done["ok"], done)
        self.assertIn("copy the title", self.plans[-1])

    def test_no_halts_at_once(self):
        h = self._start("change", "leave it", ["key cmd+c"] * 9, steer_after=3.0)
        h.pilot.say("copy the note", "voice")
        time.sleep(0.1)
        e0 = h.pilot.epoch
        h.pilot.say("no, not that", "voice")
        self.assertGreater(h.pilot.epoch, e0)

    def test_a_request_meant_for_somebody_else_is_let_go_quietly(self):
        h = self._start("aside", "x", ["key cmd+c", 'done "Copied."'], for_me="other")
        r = h.pilot.say("did you eat yet", "voice")
        done = h.wait_done(r["task_id"], timeout=20)
        self.assertEqual((done["ok"], done["steps"]), (False, 0))
        self.assertEqual([x for x in h.input_log() if x["method"] == "key"], [])
        self.assertIsNone(h.pilot._last_task)


if __name__ == "__main__":
    unittest.main()
