"""Knowing where things are: before a task's first look the loop notes the
location of every other app's front window, so a folder named in the goal has
a path even when its window was never in front during this task."""
import json
import unittest

from pilot.tests.helpers import Harness, frontmost, last_user_text, reply


def _rule(body, idx, srv):
    srv.state.setdefault("texts", []).append(last_user_text(body))
    if frontmost(body) != "Editor":
        return reply({"actions": [{"do": "activate", "app": "Editor"}]})
    return reply({"actions": [{"do": "done", "summary": "ok"}]})


class PlacesTests(unittest.TestCase):
    def setUp(self):
        self.h = None

    def tearDown(self):
        if self.h:
            self.h.close()

    def _second_task_first_text(self, **cfg):
        """Put Editor in front with one task, then start an unrelated task and
        return the first screen text the model is sent for it."""
        self.h = h = Harness(_rule, mode="ax", **cfg)
        r = h.pilot.say("bring the editor forward")
        self.assertTrue(h.wait_done(r["task_id"])["ok"])
        n = len(h.model.state["texts"])
        r = h.pilot.say("save this in the Harbor folder", fresh=True)
        self.assertTrue(h.wait_done(r["task_id"])["ok"])
        return h.model.state["texts"][n]

    def test_other_apps_window_locations_are_known_before_the_first_look(self):
        text = self._second_task_first_text()
        self.assertIn("Frontmost app: Editor", text)
        # Files was never in front during this task; only the survey can know this.
        self.assertIn("Places seen earlier in this task:", text)
        self.assertIn("Files window", text)
        self.assertIn("/Volumes/Demo/Harbor", text)

    def test_survey_can_be_turned_off(self):
        text = self._second_task_first_text(seed_places_ms=0)
        self.assertIn("Frontmost app: Editor", text)
        self.assertNotIn("/Volumes/Demo/Harbor", text)

    def test_survey_posts_no_input_and_is_journalled(self):
        self.h = h = Harness(_rule, mode="ax")
        r = h.pilot.say("bring the editor forward")
        h.wait_done(r["task_id"])
        with open(h.pilot.journal.task_path(r["task_id"])) as f:
            rows = [x for x in map(json.loads, f) if x.get("kind") == "places_seeded"]
        self.assertEqual(len(rows), 1)                # once per task, not once per step
        self.assertEqual([x["method"] for x in h.input_log()], ["activate"])


if __name__ == "__main__":
    unittest.main()
