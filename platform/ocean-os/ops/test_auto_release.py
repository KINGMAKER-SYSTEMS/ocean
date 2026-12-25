import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from auto_release import REQUIRED_JOBS, latest_stable_tag, main_head_green, patch_candidate


class ReleaseCandidateTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(directory.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Release fixture")
        self.git("config", "user.email", "release@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.commit("code.py", "original")
        self.git("tag", "-a", "v0.2.9", "-m", "release")
        for tag in ("v0.2.8", "v0.2.10-rc.1", "v00.2.99"):
            self.git("tag", tag)

    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def commit(self, name, content):
        path = Path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        self.git("add", "--", name)
        self.git("commit", "-qm", f"Change {name}")

    def candidate(self):
        return patch_candidate(self.git("rev-parse", "HEAD"))[0]

    def test_no_new_commits(self):
        self.assertIsNone(self.candidate())

    def test_docs_only_commits(self):
        for path in ("README.md", "nested/guide.md", "docs/config.json", "events/log"):
            self.commit(path, "docs")
        self.assertIsNone(self.candidate())

    def test_reverted_code_still_counts(self):
        self.commit("code.py", "changed")
        self.git("revert", "--no-edit", "HEAD")
        self.assertEqual(self.candidate(), "v0.2.10")

    def test_rename_into_docs_still_counts(self):
        self.git("mv", "code.py", "guide.md")
        self.git("commit", "-qm", "Rename code")
        self.assertEqual(self.candidate(), "v0.2.10")

    def test_patch_bump_uses_highest_stable_version(self):
        self.git("tag", "v0.2.10")
        self.commit("code.py", "changed")
        self.assertEqual(self.candidate(), "v0.2.11")

    def test_versions_compare_numerically(self):
        self.assertEqual(latest_stable_tag(["v9.12.3", "v10.0.0", "v11.0.0-rc.1"]), (10, 0, 0))
        self.assertIsNone(latest_stable_tag(["v11.0.0-rc.1"]))


class CheckTests(unittest.TestCase):
    def setUp(self):
        self.head = "current-main"
        self.run = dict(head_sha=self.head, status="completed", conclusion="success")
        self.jobs = [
            dict(name=name, status="completed", conclusion="success")
            for name in sorted(REQUIRED_JOBS)
        ]

    def test_a_job_that_a_change_cannot_affect_may_be_skipped(self):
        self.jobs.append(dict(name="Daemon", status="completed", conclusion="skipped"))
        self.assertTrue(main_head_green(self.head, self.run, self.jobs))

    def test_a_skipped_build_is_not_releasable(self):
        for job in self.jobs:
            with self.subTest(job=job["name"]):
                job["conclusion"] = "skipped"
                self.assertFalse(main_head_green(self.head, self.run, self.jobs))
                job["conclusion"] = "success"

    def test_pending_and_red_run_or_job(self):
        for result in (self.run, self.jobs[0]):
            for status, conclusion in (("in_progress", None), ("completed", "failure")):
                with self.subTest(status=status, result=result):
                    result.update(status=status, conclusion=conclusion)
                    self.assertFalse(main_head_green(self.head, self.run, self.jobs))
            result.update(status="completed", conclusion="success")

    def test_stale_or_missing_checks(self):
        self.assertFalse(main_head_green("new-main", self.run, self.jobs))
        self.assertFalse(main_head_green(self.head, {}, []))
        self.assertFalse(main_head_green(self.head, self.run, self.jobs[:-1]))


if __name__ == "__main__":
    unittest.main()
