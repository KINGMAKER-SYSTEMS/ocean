"""What an app's closed menus show a step did: the undo command's name and commands that became available."""
import unittest

from pilot.menus import state, state_changes
from pilot.places import resolve_place
from pilot.tests.helpers import Harness, chunks, find, last_user_text


def bar(undo=("Undo", False), crop=False, copy=False, extra=None, truncated=False):
    return {"truncated": truncated, "menus": [
        {"title": "Apple", "items": [{"title": "About This Mac", "enabled": True}]},
        {"title": "Viewer", "items": [{"title": "Hide Others", "enabled": not crop, "shortcut": "cmd+alt+h"}]},
        {"title": "Edit", "items": [
            {"title": undo[0], "enabled": undo[1], "shortcut": "cmd+z"},
            {"title": "Redo", "enabled": False, "shortcut": "cmd+shift+z"},
            {"title": "Copy", "enabled": copy, "shortcut": "cmd+c"},
            {"title": "Copy", "enabled": True, "alternate": True}] + list(extra or [])},
        {"title": "Tools", "items": [{"title": "Crop", "enabled": crop, "shortcut": "cmd+k"},
                                     {"title": "Annotate", "enabled": True, "submenu": [
                                         {"title": "Text", "enabled": True}]}]}]}


class MenuState(unittest.TestCase):
    def test_a_selection_shows_as_commands_that_became_available(self):
        out = state_changes(state(bar()), state(bar(crop=True, copy=True)))
        self.assertEqual(out, ["Menu commands you can choose now that you could not before: Edit > Copy, Tools > Crop."])

    def test_the_undo_command_is_found_by_its_shortcut_and_its_new_name_is_reported(self):
        s = state(bar(undo=("Annuler Rogner", True)))
        self.assertEqual(s["undo"], ("Annuler Rogner", True))
        self.assertNotIn("Edit > Annuler Rogner", s["on"])
        out = state_changes(state(bar(crop=True)), state(bar(undo=("Undo Crop", True))))
        self.assertEqual(out[0], 'The undo command now reads "Undo Crop" (it read "Undo").')
        self.assertEqual(out[1], "Menu commands that can no longer be chosen: Tools > Crop.")
        again = state_changes(state(bar(undo=("Undo Crop", True))), state(bar(undo=("Undo Crop", True))))
        self.assertEqual(again, [])

    def test_undo_becoming_available_and_running_out(self):
        self.assertEqual(state_changes(state(bar()), state(bar(undo=("Undo", True)))),
                         ['The undo command "Undo" can be chosen now (it could not before).'])
        self.assertEqual(state_changes(state(bar(undo=("Undo Typing", True))), state(bar(undo=("Undo", False)))),
                         ["The undo command can no longer be chosen: nothing is left to undo here."])

    def test_the_app_menu_alternates_and_items_in_only_one_read_are_left_out(self):
        a = state(bar())
        self.assertNotIn("Viewer > Hide Others", a["on"])
        self.assertIs(a["on"]["Edit > Copy"], False)          # the alternate did not overwrite it
        b = state(bar(extra=[{"title": "report.pdf", "enabled": True}]))
        self.assertEqual(state_changes(a, b), [])
        self.assertEqual(state_changes(None, b), [])

    def test_a_panel_greying_out_the_whole_bar_is_not_listed(self):
        many = [{"title": "Command %d" % i, "enabled": True} for i in range(14)]
        off = [dict(m, enabled=False) for m in many]
        out = state_changes(state(bar(undo=("Undo Typing", True), extra=many)), state(bar(undo=("Undo Typing", False), extra=off)))
        self.assertEqual(out, [])

    def test_long_lists_are_summed_up(self):
        some = [{"title": "Command %d" % i, "enabled": False} for i in range(9)]
        on = [dict(m, enabled=True) for m in some]
        out = state_changes(state(bar(extra=some)), state(bar(extra=on)))
        self.assertEqual(len(out), 1)
        self.assertTrue(out[0].endswith("and 3 more."), out)


class InTheLoop(unittest.TestCase):
    def tearDown(self):
        h = getattr(self, "h", None)
        if h is not None:
            h.close()

    def test_the_planner_is_told_what_the_menus_show_its_step_did(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks("press %d" % find(body, "notes.txt"))
            return chunks('done "ok"')
        self.h = h = Harness(rule)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("select the notes")
        h.wait_done(r["task_id"], timeout=20)
        first, second = last_user_text(h.model.requests[0]["body"]), last_user_text(h.model.requests[1]["body"])
        self.assertNotIn("Menu commands you can choose now", first)
        self.assertIn("Menu commands you can choose now that you could not before:", second)
        self.assertIn("File > Move to Trash", second)

    def test_it_can_be_switched_off(self):
        def rule(body, idx, srv):
            n = srv.state["n"] = srv.state.get("n", 0) + 1
            if n == 1:
                return chunks("press %d" % find(body, "notes.txt"))
            return chunks('done "ok"')
        self.h = h = Harness(rule, menu_changes=False)
        h.fake("_fake.front", {"app": "Files"})
        r = h.pilot.say("select the notes")
        h.wait_done(r["task_id"], timeout=20)
        self.assertNotIn("Menu commands you can choose now", last_user_text(h.model.requests[1]["body"]))


class PlaceLines(unittest.TestCase):
    def test_a_whole_place_line_copied_by_the_planner_still_finds_the_folder(self):
        places = {'Finder window "Mail"': "/Users/sam/scratch/Bench/Mail"}
        for said in ("Mail = /Users/sam/scratch/Bench/Mail", "Mail is at /Users/sam/scratch/Bench/Mail",
                     '"Mail" = /Users/sam/elsewhere/Mail'):
            self.assertEqual(resolve_place(said, places, search=False)[0], "/Users/sam/scratch/Bench/Mail", said)

    def test_the_path_in_such_a_line_is_used_when_it_is_a_folder_on_disk(self):
        import tempfile
        d = tempfile.mkdtemp(prefix="pilot-place-")
        try:
            self.assertEqual(resolve_place("Somewhere = %s" % d, {}, search=False), (d.rstrip("/"), "path", []))
        finally:
            import os
            os.rmdir(d)


if __name__ == "__main__":
    unittest.main()
