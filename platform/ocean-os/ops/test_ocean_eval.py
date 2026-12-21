"""Focused checks for the QA01 evaluation command and its offline wire contract."""

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import ocean_eval as runner


class EvaluationTest(unittest.TestCase):
    def setUp(self):
        scratch = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(scratch).resolve()
        self.run_dir = self.root / "result"
        self.suite = runner.read_json(runner.FIXTURES / "smoke.json")

    def run_cli(self, *argv):
        with contextlib.redirect_stdout(io.StringIO()):
            return runner.main(list(map(str, argv)))

    def new_run(self, *options):
        return ("run", self.run_dir, "--daemon", sys.executable, *options)

    def fixture_turn(self, _config, case, worktree, folder, _lock):
        target = worktree / case["write"]["path"]
        self.assertEqual(target.read_text(), "pending\n")
        self.assertFalse((worktree / "untracked.txt").exists())
        target.write_text(case["write"]["content"])
        finished = {"type": "turn_finished", "status": "completed"}
        (folder / "trace.jsonl").write_text(json.dumps(finished) + "\n")
        return {"daemon_revision": "test-double", "terminal_event": finished}

    def results(self):
        return runner.read_json(self.run_dir / "results.json")["cases"]

    def test_pinned_dirty_parent_pass_failure_and_artifacts(self):
        parent = self.root / "parent"
        parent.mkdir()
        runner.git(parent, "init", "--quiet", "--object-format=sha1")
        with (runner.FIXTURES / "smoke.fast-import").open("rb") as seed:
            runner.git(parent, "fast-import", "--quiet", stdin=seed)
        runner.git(parent, "checkout", "--quiet", "fixture")
        tracked = parent / "answer.txt"
        tracked.write_text("staged\n")
        runner.git(parent, "add", "answer.txt")
        tracked.write_text("unstaged\n")
        (parent / "untracked.txt").write_text("untracked\n")
        before = runner.git(parent, "status", "--porcelain=v1", capture_output=True).stdout
        index = (parent / ".git/index").read_bytes()
        worktrees = runner.git(parent, "worktree", "list", "--porcelain", capture_output=True).stdout

        with patch.object(runner, "execute_turn", side_effect=self.fixture_turn) as turn:
            self.assertEqual(
                self.run_cli(*self.new_run(
                    "--repo", parent, "--suite", runner.FIXTURES / "smoke.json",
                )),
                1,
            )
            self.assertEqual(self.run_cli("resume", self.run_dir), 1)
            self.assertEqual(turn.call_count, 2)

        passed, failed = self.results()
        self.assertEqual([(r["status"], r["score"]) for r in (passed, failed)],
                         [("passed", 1), ("failed", 0)])
        for result, replacement in ((passed, "ready"), (failed, "wrong")):
            artifacts = {k: self.run_dir / v for k, v in result["artifacts"].items()}
            self.assertIn(f"+{replacement}\n", artifacts["patch.diff"].read_text())
            self.assertIn("turn_finished", artifacts["trace.jsonl"].read_text())
            self.assertTrue(artifacts["test.log"].is_file())
            self.assertFalse((self.run_dir / result["id"] / "worktree").exists())
        self.assertEqual(tracked.read_text(), "unstaged\n")
        self.assertEqual((parent / "untracked.txt").read_text(), "untracked\n")
        self.assertEqual((parent / ".git/index").read_bytes(), index)
        self.assertEqual(runner.git(parent, "status", "--porcelain=v1", capture_output=True).stdout, before)
        self.assertEqual(runner.git(parent, "worktree", "list", "--porcelain", capture_output=True).stdout,
                         worktrees)

    def test_interrupted_turn_is_never_replayed_and_next_case_runs(self):
        with patch.object(runner, "execute_turn", side_effect=KeyboardInterrupt) as interrupted:
            self.assertEqual(self.run_cli(*self.new_run()), 130)
            self.assertEqual(interrupted.call_count, 1)
        with patch.object(runner, "execute_turn", side_effect=self.fixture_turn) as resumed:
            self.assertEqual(self.run_cli("resume", self.run_dir), 2)
            self.assertEqual(resumed.call_count, 1)
            self.assertEqual(resumed.call_args.args[1]["id"], "intentional-failure")
        self.assertEqual([r["status"] for r in self.results()], ["interrupted", "failed"])

    def test_resume_scores_a_finished_turn_without_submitting_it_again(self):
        with patch.object(runner, "execute_turn", side_effect=self.fixture_turn) as turn:
            with patch.object(runner, "save_patch", side_effect=KeyboardInterrupt):
                self.assertEqual(self.run_cli(*self.new_run()), 130)
            self.assertEqual(self.run_cli("resume", self.run_dir), 1)
            self.assertEqual([call.args[1]["id"] for call in turn.call_args_list],
                             ["pass", "intentional-failure"])
        self.assertEqual([r["score"] for r in self.results()], [1, 0])

    def test_started_verifier_is_not_replayed(self):
        with patch.object(runner, "execute_turn", side_effect=self.fixture_turn):
            with patch.object(runner, "guarded_process", side_effect=KeyboardInterrupt):
                self.assertEqual(self.run_cli(*self.new_run()), 130)
            self.assertEqual(self.run_cli("resume", self.run_dir), 2)
        self.assertEqual([r["status"] for r in self.results()], ["interrupted", "failed"])

    def test_deadline_stops_verifier_group(self):
        with (self.root / ".lock").open("a") as lock, (self.root / "log").open("wb") as log:
            with self.assertRaises(runner.DeadlineExceeded):
                with runner.deadline(1), runner.guarded_process(
                    ["sh", "-c", "sleep 60"], self.root, runner.clean_env(self.root), log, lock,
                ) as child:
                    child.wait()
            self.assertIsNotNone(child.poll())

    def test_missing_verifier_is_an_error_without_a_score(self):
        self.suite["cases"][0]["test"] = [str(self.root / "missing-verifier")]
        (self.root / "smoke.json").write_text(json.dumps(self.suite))
        shutil.copyfile(runner.FIXTURES / "smoke.fast-import", self.root / "smoke.fast-import")
        with patch.object(runner, "FIXTURES", self.root):
            with patch.object(runner, "execute_turn", side_effect=self.fixture_turn):
                self.assertEqual(self.run_cli(*self.new_run()), 2)
        self.assertEqual(self.results()[0]["status"], "error")
        self.assertIsNone(self.results()[0]["score"])
        self.assertEqual(self.results()[0]["test_exit_code"], 127)

    def test_unsafe_inputs_are_rejected_before_daemon_execution(self):
        with patch.object(runner, "execute_turn") as turn, contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.run_cli(*self.new_run("--model", "gpt-5.5")), 2)
            self.assertEqual(self.run_cli(*self.new_run("--max-cost-usd", "0.01")), 2)
            self.assertFalse(self.run_dir.exists())
            self.assertEqual(self.run_cli("resume", self.root), 2)
            self.assertFalse((self.root / ".lock").exists())
            turn.assert_not_called()
        invalid = copy.deepcopy(self.suite)
        invalid["cases"][0]["write"]["path"] = ".Git/config"
        with self.assertRaises(runner.EvalError):
            runner.validate_suite(invalid)
        outside = self.root / "outside"
        outside.write_text("live profile")
        (self.root / "link").symlink_to(outside)
        with self.assertRaises(runner.EvalError):
            runner.validate_write(self.root, {"path": "link"})

    def test_resume_revalidates_candidate_and_case_paths(self):
        with patch.object(runner, "execute_turn", side_effect=KeyboardInterrupt):
            self.assertEqual(self.run_cli(*self.new_run()), 130)
        config_path = self.run_dir / "run.json"
        config = runner.read_json(config_path)
        with patch.object(runner, "execute_turn") as turn, contextlib.redirect_stderr(io.StringIO()):
            runner.save_json(config_path, {**config, "endpoint": "fake", "model": "ollama/live"})
            self.assertEqual(self.run_cli("resume", self.run_dir), 2)
            config["suite"]["cases"][0]["id"] = "../../outside"
            runner.save_json(config_path, config)
            self.assertEqual(self.run_cli("resume", self.run_dir), 2)
            turn.assert_not_called()

    def test_live_listener_is_refused_before_post(self):
        with patch.object(runner, "request", return_value={"member_id": "live"}) as request:
            with self.assertRaisesRegex(runner.EvalError, "not the disposable"):
                runner.mutate(4780, "qa01-disposable", "/v1/agent/turns", {})
            self.assertEqual(request.call_count, 1)
            self.assertEqual(request.call_args.args[1:], ("GET", "/v1/identity"))

    def test_daemon_process_environment_excludes_ambient_profile_and_credentials(self):
        with patch.dict(os.environ, {"OCEAN_CONFIG_DIR": "/live", "OPENAI_API_KEY": "live",
                                     "OCEAN_PROVIDER_FALLBACK": "live", "HOME": "/live"}):
            env = runner.clean_env(self.root)
        for key in ("OCEAN_CONFIG_DIR", "OPENAI_API_KEY", "OCEAN_PROVIDER_FALLBACK"):
            self.assertNotIn(key, env)
        self.assertEqual(env["HOME"], str(self.root))

    def test_scripted_openai_reply_and_scoped_tool_trace(self):
        def first_event(body):
            return json.loads(body.splitlines()[0][5:])["choices"][0]

        write = self.suite["cases"][0]["write"]
        first = first_event(runner.scripted_reply("qa01-scripted", [{"role": "user"}], write))
        self.assertEqual(first["finish_reason"], "tool_calls")
        self.assertEqual(json.loads(first["delta"]["tool_calls"][0]["function"]["arguments"]), write)
        done = first_event(runner.scripted_reply("qa01-scripted", [{"role": "tool"}], write))
        self.assertEqual(done["finish_reason"], "stop")

        def event(kind, turn="mine"):
            return {"type": kind, "turn_id": turn, "session_id": "session"}

        events = [event("turn_finished", "other"), event("tool_call_started"),
                  event("tool_call_finished"), event("turn_finished")]
        wire = io.BytesIO(b"".join(b"data: " + json.dumps(e).encode() + b"\n\n" for e in events))
        trace = io.StringIO()
        self.assertEqual(runner.read_trace(wire, trace, "session", "mine"), events[-1])
        self.assertEqual(list(map(json.loads, trace.getvalue().splitlines())), events[1:])

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_offline_smoke(self):
        binary = os.environ["OCEAN_EVAL_TEST_DAEMON"]
        proc = subprocess.run(
            [sys.executable, "-IB", runner.__file__, "run", str(self.run_dir),
             "--daemon", binary, "--profile", "tui"],
            text=True, capture_output=True, timeout=75,
        )
        logs = "\n".join(path.read_text() for path in self.run_dir.glob("*/daemon.log"))
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr + logs)
        self.assertEqual([r["score"] for r in self.results()], [1, 0])
        for case, expected in zip(self.results(), ("ready", "wrong"), strict=True):
            paths = {key: self.run_dir / value for key, value in case["artifacts"].items()}
            trace = [json.loads(line) for line in paths["trace.jsonl"].read_text().splitlines()]
            tool_results = [event["result"] for event in trace if event["type"] == "tool_call_finished"]
            self.assertTrue(any(event["type"] == "tool_call_started" for event in trace))
            self.assertEqual([result["ok"] for result in tool_results], [True])
            self.assertEqual(trace[-1]["type"], "turn_finished")
            self.assertIn(f"+{expected}\n", paths["patch.diff"].read_text())


class ComputerUseTasksTest(unittest.TestCase):
    def setUp(self):
        self.doc = runner.read_json(runner.FIXTURES / "computer-use" / "tasks.json")

    def reject(self, mutate, message):
        doc = copy.deepcopy(self.doc)
        mutate(doc)
        with self.assertRaisesRegex(runner.EvalError, message):
            runner.validate_computer_use_tasks(doc)

    def test_committed_tasks_validate(self):
        runner.validate_computer_use_tasks(self.doc)
        ids = [task["id"] for task in self.doc["tasks"]]
        self.assertGreaterEqual(len(ids), 20)
        self.assertTrue(any(task["start"].get("page") for task in self.doc["tasks"]))
        self.assertTrue(any(task["start"].get("files") for task in self.doc["tasks"]))

    def test_duplicate_id_rejected(self):
        self.reject(lambda d: d["tasks"][1].update(id=d["tasks"][0]["id"]), "duplicate task ID")

    def test_invalid_id_rejected(self):
        self.reject(lambda d: d["tasks"][0].update(id="Bad_ID"), "invalid or duplicate")

    def test_missing_check_rejected(self):
        self.reject(lambda d: d["tasks"][0].pop("check"), "exactly id, start")

    def test_unknown_check_type_rejected(self):
        self.reject(lambda d: d["tasks"][0]["check"].update(type="shell"), "known type")

    def test_check_needs_exactly_one_matcher(self):
        def both(doc):
            task = next(t for t in doc["tasks"] if t["check"]["type"] == "file_text")
            task["check"].update(equals="a", contains="a")

        self.reject(both, "exactly one")

    def test_budget_bounds_rejected(self):
        for value in (0, 51, True, "5"):
            with self.subTest(value=value):
                self.reject(lambda d: d["tasks"][0].update(step_budget=value), "step_budget")

    def test_traversing_paths_rejected(self):
        def check_path(doc):
            task = next(t for t in doc["tasks"] if t["check"]["type"] == "file_exists")
            task["check"]["path"] = "../escape.txt"

        def start_file(doc):
            task = next(t for t in doc["tasks"] if t["start"].get("files"))
            task["start"]["files"]["a/../../x"] = ""

        self.reject(check_path, "must not traverse")
        self.reject(start_file, "must not traverse")
        self.reject(lambda d: d["tasks"][0]["start"].update(page="/etc/passwd"), "must not traverse|nonempty")

    def test_missing_fixture_page_rejected(self):
        self.reject(lambda d: d["tasks"][0]["start"].update(page="pages/missing.html"), "not found")

    def test_too_few_tasks_rejected(self):
        self.reject(lambda d: d["tasks"].pop(), "at least 20")


if __name__ == "__main__":
    unittest.main()
