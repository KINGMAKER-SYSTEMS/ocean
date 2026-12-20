"""Getting unstuck: reasoning is switched on only for the step after the loop
notices it is going nowhere, and the same move repeated is stopped even when
the screen keeps changing."""
import unittest

from pilot.tests.helpers import Harness, elements, frontmost, last_user_text, reply


def _waiting(e):
    return e["event"] == "state" and e.get("detail") == "waiting for your answer"


class StuckTests(unittest.TestCase):
    def setUp(self):
        self.h = None

    def tearDown(self):
        if self.h:
            self.h.close()

    def test_reasoning_is_requested_only_after_a_step_changes_nothing(self):
        def rule(body, idx, srv):
            srv.state.setdefault("effort", []).append(body.get("reasoning_effort"))
            srv.state.setdefault("max_tokens", []).append(body.get("max_tokens"))
            return reply({"actions": [{"do": "key", "combo": "down"}]})
        self.h = h = Harness(rule, mode="ax")
        h.pilot.say("go down until something happens")
        h.wait_event(_waiting)
        effort = h.model.state["effort"]
        self.assertEqual(effort[0], "none")          # the normal fast path
        self.assertEqual(effort[1], "none")
        self.assertIn("low", effort[2:])              # after the repeat that changed nothing
        i = effort.index("low")
        self.assertEqual(h.model.state["max_tokens"][i], h.pilot.cfg.stuck_max_tokens)
        self.assertEqual(h.model.state["max_tokens"][0], h.pilot.cfg.max_tokens)

    def test_reasoning_can_be_turned_off(self):
        def rule(body, idx, srv):
            srv.state.setdefault("effort", []).append(body.get("reasoning_effort"))
            return reply({"actions": [{"do": "key", "combo": "down"}]})
        self.h = h = Harness(rule, mode="ax", stuck_reasoning="")
        h.pilot.say("go down until something happens")
        h.wait_event(_waiting)
        self.assertEqual(set(h.model.state["effort"]), {"none"})

    def test_same_move_is_stopped_even_when_the_screen_keeps_changing(self):
        def rule(body, idx, srv):
            srv.state.setdefault("effort", []).append(body.get("reasoning_effort"))
            srv.state.setdefault("texts", []).append(last_user_text(body))
            if frontmost(body) != "Editor":
                return reply({"actions": [{"do": "activate", "app": "Editor"}]})
            ta = [e for e in elements(body) if e["role"] == "textarea"][0]
            return reply({"actions": [{"do": "type", "target": ta["idx"], "text": "x"}]})
        self.h = h = Harness(rule, mode="ax")
        h.pilot.say("fill the page")
        ev = h.wait_event(_waiting, timeout=20.0)
        self.assertIsNotNone(ev)
        typed = [x for x in h.input_log() if x["method"] in ("type", "ax_set_value")]
        self.assertLessEqual(len(typed), 4)           # the fifth identical move is not sent
        self.assertGreaterEqual(len(typed), 3)
        self.assertTrue(any("times recently" in t for t in h.model.state["texts"]))
        self.assertIn("low", h.model.state["effort"])  # it was given a chance to think first


if __name__ == "__main__":
    unittest.main()
