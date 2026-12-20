"""Old task journals and saved frames are dropped; nothing else is touched."""

import os
import tempfile
import time
import unittest

from pilot.journal import Journal


class Retention(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.state = os.path.join(self.tmp.name, "state")
        self.j = Journal(self.state)

    def tearDown(self):
        self.tmp.cleanup()

    def _task(self, n, age_days=0.0, frames=0):
        tid = "20261201-1200%02d-%06x" % (n, n)
        self.j.write(tid, "task_start", {"goal": "g%d" % n})
        self.j.index({"id": tid, "goal": "g%d" % n, "started": float(n)})
        p = self.j.task_path(tid)
        t = time.time() - age_days * 86400 - (100 - n)   # larger n is newer
        os.utime(p, (t, t))
        if frames:
            d = os.path.join(self.state, "frames", tid)
            os.makedirs(d)
            for i in range(frames):
                open(os.path.join(d, "%d.jpg" % i), "wb").close()
        return tid

    def test_keeps_the_newest_and_drops_the_rest(self):
        ids = [self._task(n, frames=1) for n in range(6)]
        self.assertEqual(self.j.prune(keep_tasks=4, max_age_days=0), 2)
        left = sorted(t["id"] for t in self.j.tasks(50))
        self.assertEqual(left, sorted(ids[2:]))
        for tid in ids[:2]:
            self.assertFalse(os.path.exists(self.j.task_path(tid)))
            self.assertFalse(os.path.exists(os.path.join(self.state, "frames", tid)))
        self.assertTrue(os.path.exists(os.path.join(self.state, "frames", ids[5])))

    def test_drops_what_is_too_old(self):
        old = self._task(1, age_days=40)
        new = self._task(2, age_days=1)
        self.assertEqual(self.j.prune(keep_tasks=0, max_age_days=30), 1)
        self.assertFalse(os.path.exists(self.j.task_path(old)))
        self.assertTrue(os.path.exists(self.j.task_path(new)))

    def test_leaves_other_files_alone(self):
        self._task(1, age_days=90)
        stray = os.path.join(self.j.tasks_dir, "notes.jsonl")
        open(stray, "w").close()
        os.utime(stray, (0, 0))
        link_target = os.path.join(self.tmp.name, "keep.txt")
        open(link_target, "w").close()
        os.symlink(link_target, os.path.join(self.j.tasks_dir, "20200101-000000-abcdef.jsonl"))
        self.j.prune(keep_tasks=0, max_age_days=30)
        self.assertTrue(os.path.exists(stray))
        self.assertTrue(os.path.exists(link_target))
        self.assertTrue(os.path.exists(self.j.index_path))

    def test_limits_of_zero_keep_everything(self):
        self._task(1, age_days=400)
        self.assertEqual(self.j.prune(keep_tasks=0, max_age_days=0), 0)

    def test_an_existing_state_folder_keeps_its_permissions(self):
        d = os.path.join(self.tmp.name, "mine")
        os.makedirs(d, mode=0o755)
        os.chmod(d, 0o755)
        Journal(d)
        self.assertEqual(os.stat(d).st_mode & 0o777, 0o755)
        self.assertEqual(os.stat(os.path.join(d, "tasks")).st_mode & 0o777, 0o700)


if __name__ == "__main__":
    unittest.main()
