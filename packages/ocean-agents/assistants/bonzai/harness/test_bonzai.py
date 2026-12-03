"""Local Git regression tests: python3 -m unittest discover -s assistants/bonzai/harness."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import bonzai


class WorktreeSafetyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.git("init", "-b", "main")
        self.git("config", "user.name", "Bonzai Test")
        self.git("config", "user.email", "bonzai@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        (self.repo / "tracked.txt").write_text("committed\n")
        self.git("add", ".")
        self.git("commit", "-m", "initial")

    def git(self, *args):
        return subprocess.run(
            ["git", "-C", str(self.repo), *args], check=True,
            capture_output=True, text=True,
        ).stdout.strip()

    def worktree(self, branch="feature"):
        path = self.root / branch.replace("/", "-")
        self.git("worktree", "add", "-b", branch, str(path))
        return path

    def assert_branch_exists(self, branch="feature"):
        self.git("rev-parse", "--verify", f"refs/heads/{branch}")

    def test_dirty_shipped_worktrees_are_kept_and_reported(self):
        for kind in ("unstaged", "staged", "untracked", "untracked-hidden-by-config"):
            with self.subTest(kind=kind):
                branch = f"feature-{kind}"
                wt = self.worktree(branch)
                file = wt / ("new.txt" if kind.startswith("untracked") else "tracked.txt")
                file.write_text("uncommitted work\n")
                if kind == "staged":
                    self.git("-C", str(wt), "add", str(file))
                if kind == "untracked-hidden-by-config":
                    self.git("config", "status.showUntrackedFiles", "no")
                result = bonzai.prune([self.repo], apply=True)
                self.assertTrue(any(branch in label for label in result["kept"]))
                self.assertFalse(result["deleted"])
                self.assertEqual(file.read_text(), "uncommitted work\n")
                self.assert_branch_exists(branch)

    def test_clean_nested_branch_worktree_is_removed(self):
        wt = self.worktree("feat/x")
        result = bonzai.prune([self.repo], apply=True)
        self.assertEqual(result["deleted"], ["repo  feat/x  (ALREADY ON MAIN)"])
        self.assertFalse(wt.exists())
        self.assertNotIn("feat/x", self.git("branch", "--format=%(refname:short)"))

    def test_suffix_collision_does_not_remove_other_worktree(self):
        wt = self.worktree("feat/x")
        self.git("branch", "x")
        real_git = bonzai.git

        def fail_delete(repo, *args, **kwargs):
            if args == ("branch", "-D", "x"):
                return "", 1
            return real_git(repo, *args, **kwargs)

        with patch.object(bonzai, "git", side_effect=fail_delete):
            self.assertFalse(bonzai.delete_branch(self.repo, "x"))
        self.assertTrue(wt.exists())
        self.assert_branch_exists("feat/x")
        self.assert_branch_exists("x")

    def test_locked_worktree_is_kept(self):
        wt = self.worktree()
        self.git("worktree", "lock", str(wt))
        self.assertFalse(bonzai.delete_branch(self.repo, "feature"))
        self.assertTrue(wt.exists())
        self.assert_branch_exists()

    def test_ignored_files_are_not_force_removed(self):
        wt = self.worktree()
        (wt / ".gitignore").write_text("ignored.txt\n")
        self.git("-C", str(wt), "add", ".gitignore")
        self.git("-C", str(wt), "commit", "-m", "ignore test file")
        file = wt / "ignored.txt"
        file.write_text("local data\n")
        self.assertFalse(bonzai.delete_branch(self.repo, "feature"))
        self.assertEqual(file.read_text(), "local data\n")
        self.assert_branch_exists()

    def test_git_inspection_errors_fail_closed(self):
        wt = self.worktree()
        real_git = bonzai.git
        for operation in ("status", "worktree"):
            with self.subTest(operation=operation):
                def fail_inspection(repo, *args, **kwargs):
                    if args[0] == operation and (operation == "status" or args[1] == "list"):
                        return "", 1
                    return real_git(repo, *args, **kwargs)

                with patch.object(bonzai, "git", side_effect=fail_inspection):
                    self.assertFalse(bonzai.delete_branch(self.repo, "feature"))
                self.assertTrue(wt.exists())
                self.assert_branch_exists()

    def test_dry_run_keeps_clean_worktree(self):
        wt = self.worktree()
        result = bonzai.prune([self.repo])
        self.assertEqual(result["would_delete"], ["repo  feature  (ALREADY ON MAIN)"])
        self.assertTrue(wt.exists())
        self.assert_branch_exists()

    def test_decisions_keep_dirty_shipped_branch(self):
        wt = self.worktree()
        file = wt / "new.txt"
        file.write_text("untracked work\n")
        decisions = self.root / "decisions.json"
        entry = {"repo": "repo", "path": str(self.repo), "branch": "feature"}
        decisions.write_text(json.dumps({"delete": [entry]}))
        result = bonzai.apply_decisions(decisions)
        self.assertEqual(result["failed"], [entry])
        self.assertFalse(result["deleted"])
        self.assertEqual(file.read_text(), "untracked work\n")
        self.assert_branch_exists()

    def decisions(self, branch="feature"):
        entry = {"repo": "repo", "path": str(self.repo), "branch": branch}
        path = self.root / "decisions.json"
        path.write_text(json.dumps({"delete": [entry]}))
        return path, entry

    def test_missing_base_keeps_unmerged_branches(self):
        self.git("branch", "feature")
        decisions, entry = self.decisions()
        self.git("branch", "-m", "main", "trunk")
        self.assertIsNone(bonzai.base_branch(self.repo))
        rows = bonzai.scan([self.repo])
        self.assertTrue(rows)
        self.assertTrue(all(row["tier"] == "work" for row in rows))
        self.assertTrue(all("error" in row for row in rows))
        self.assertFalse(bonzai.prune([self.repo], drop_noise=True, apply=True)["deleted"])
        self.assertEqual(bonzai.apply_decisions(decisions)["failed"], [entry])
        self.assert_branch_exists()

    def test_remote_default_without_local_branch_and_with_slashes(self):
        self.git("branch", "-m", "main", "trunk")
        self.git("update-ref", "refs/remotes/origin/release/stable", "HEAD")
        self.git("symbolic-ref", "refs/remotes/origin/HEAD",
                 "refs/remotes/origin/release/stable")
        self.git("checkout", "-b", "feature")
        (self.repo / "tracked.txt").write_text("real work\n")
        self.git("commit", "-am", "implement feature")
        base = bonzai.base_branch(self.repo)
        self.assertEqual(base, "refs/remotes/origin/release/stable")
        self.assertEqual(bonzai.classify(self.repo, base, "feature")[0], "work")
        self.assertFalse(any("feature" in label for label in bonzai.prune([self.repo], apply=True)["deleted"]))
        self.assert_branch_exists()

    def test_invalid_remote_default_falls_back_to_verified_local_base(self):
        self.git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/missing")
        self.assertEqual(bonzai.base_branch(self.repo), "refs/heads/main")
        self.git("branch", "-m", "main", "master")
        self.assertEqual(bonzai.base_branch(self.repo), "refs/heads/master")

    def test_all_classification_git_errors_prevent_deletion(self):
        self.git("checkout", "-b", "feature")
        (self.repo / "tracked.txt").write_text("unique work\n")
        self.git("commit", "-am", "standup: unique work")
        self.git("checkout", "main")
        decisions, entry = self.decisions()
        real_git = bonzai.git
        operations = [
            ("cherry",), ("log", "main..feature", "--format=%s"),
            ("diff", "--name-only"), ("diff", "--shortstat"),
            ("log", "-1", "--format=%cr"), ("log", "-1", "--format=%cI"),
        ]
        for operation in operations:
            with self.subTest(operation=operation):
                def fail(repo, *args, **kwargs):
                    normalized = tuple(a.replace("refs/heads/main", "main") for a in args)
                    if normalized[:len(operation)] == operation:
                        if kwargs.get("check"):
                            raise RuntimeError("simulated Git inspection error")
                        return "", 1
                    return real_git(repo, *args, **kwargs)

                with patch.object(bonzai, "git", side_effect=fail):
                    tier, tag, detail = bonzai.classify(self.repo, "main", "feature")
                    self.assertEqual((tier, tag), ("work", "GIT ERROR"))
                    self.assertIn("error", detail)
                    self.assertFalse(bonzai.prune([self.repo], drop_noise=True, apply=True)["deleted"])
                    self.assertEqual(bonzai.apply_decisions(decisions)["failed"], [entry])
                self.assert_branch_exists()

    def test_invalid_cherry_ref_is_not_shipped(self):
        self.assertEqual(bonzai.classify(self.repo, "missing", "main")[0], "work")

    def test_decisions_use_scanned_absolute_path_outside_dev(self):
        self.git("branch", "feature")
        rows = bonzai.scan([self.repo])
        self.assertEqual(rows[0]["path"], str(self.repo))
        path = self.root / "decisions.json"
        entry = {key: rows[0][key] for key in ("repo", "path", "branch")}
        path.write_text(json.dumps({"delete": [entry]}))
        self.assertEqual(bonzai.apply_decisions(path)["deleted"], [entry])
        self.assertNotIn("feature", self.git("branch", "--format=%(refname:short)"))

    def test_legacy_and_missing_path_decisions_are_refused(self):
        self.git("branch", "feature")
        entries = ["repo  feature", {"branch": "feature"},
                   {"path": "repo", "branch": "feature"},
                   {"path": str(self.root / "missing"), "branch": "feature"}]
        path = self.root / "decisions.json"
        path.write_text(json.dumps({"delete": entries}))
        result = bonzai.apply_decisions(path)
        self.assertEqual(result["failed"], entries)
        self.assertFalse(result["deleted"])
        self.assert_branch_exists()


if __name__ == "__main__":
    unittest.main()
