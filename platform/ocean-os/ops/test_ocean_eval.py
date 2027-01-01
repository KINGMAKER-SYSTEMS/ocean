"""Focused checks for the QA01 evaluation command and its offline wire contract."""

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid
from unittest.mock import Mock, patch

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

    def test_a_request_that_the_daemon_does_not_answer_is_a_timeout(self):
        with patch.object(runner, "execute_turn", side_effect=TimeoutError("timed out")):
            self.assertEqual(self.run_cli(*self.new_run("--only", "pass")), 2)
        self.assertEqual([r["status"] for r in self.results()], ["timeout"])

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

    def test_a_daemon_that_listens_before_it_answers_is_waited_for(self):
        with socket.create_server(("127.0.0.1", 0)) as listener:
            def answer_late():
                time.sleep(2.5)
                with listener.accept()[0] as connection, connection.makefile("rwb") as stream:
                    for _ in range(2):
                        while stream.readline() != b"\r\n":
                            pass
                        body = b'{"member_id": "m", "service": "ocean-daemon", "rev": "r"}'
                        stream.write(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
                        stream.flush()

            server = threading.Thread(target=answer_late, daemon=True)
            server.start()
            child = Mock(poll=Mock(return_value=None))
            self.assertEqual(runner.wait_for_daemon(child, listener.getsockname()[1], "m"), "r")
            server.join()

    def test_daemon_process_environment_excludes_ambient_profile_and_credentials(self):
        with patch.dict(os.environ, {"OCEAN_CONFIG_DIR": "/live", "OPENAI_API_KEY": "live",
                                     "OCEAN_PROVIDER_FALLBACK": "live", "HOME": "/live"}):
            env = runner.clean_env(self.root)
        for key in ("OCEAN_CONFIG_DIR", "OPENAI_API_KEY", "OCEAN_PROVIDER_FALLBACK"):
            self.assertNotIn(key, env)
        self.assertEqual(env["HOME"], str(self.root))

    def test_the_trace_of_one_turn_is_read_to_its_end(self):
        def event(kind, turn="mine"):
            return {"type": kind, "turn_id": turn, "session_id": "session"}

        events = [event("turn_finished", "other"), event("tool_call_started"),
                  event("tool_call_finished"), event("turn_finished")]
        wire = io.BytesIO(b"".join(b"data: " + json.dumps(e).encode() + b"\n\n" for e in events))
        trace = io.StringIO()
        self.assertEqual(runner.read_trace(wire, trace, "session", "mine"), events[-1])
        self.assertEqual(list(map(json.loads, trace.getvalue().splitlines())), events[1:])

    def grep_case(self):
        case = self.suite["cases"][0]
        del case["write"]
        case["call"] = {"name": "grep", "arguments": {"pattern": "pending"}}
        case["test"] = ["grep", "-x", "pending", "answer.txt"]
        self.suite["cases"] = [case]
        return case

    def test_scripted_case_is_one_write_or_one_read_only_call(self):
        def check(suite):
            runner.validate_suite(suite)
            runner.validate_candidate(
                suite, "scripted", runner.MODELS["scripted"][0], "cli", 30, 0, None,
            )

        write = self.suite["cases"][0]["write"]
        case = self.grep_case()
        check(self.suite)
        for fields, message in (
            ({"write": write}, "a write, a call or steps"),
            ({"call": None}, "a write, a call or steps in every case"),
            ({"call": {**case["call"], "name": "bash"}}, "one of glob, grep, ls, read"),
            ({"call": {**case["call"], "arguments": "pending"}}, "name and arguments"),
            ({"call": {"name": "grep"}}, "name and arguments"),
        ):
            with self.subTest(message), self.assertRaisesRegex(runner.EvalError, message):
                check({**self.suite, "cases": [{**case, **fields}]})

    def test_a_script_that_cannot_be_played_is_refused(self):
        case = {"id": "a", "prompt": "Do it.", "test": ["true"], "steps": [{"reply": "Done."}]}
        runner.validate_suite({**self.suite, "cases": [case]})
        for fields, message in (
            ({"steps": []}, "nonempty list"),
            ({"steps": [{"expect": {}}]}, "step 1 needs one of"),
            ({"steps": [{"reply": "x"}, {"reply": "x", "body": {}}]}, "step 2 needs one of"),
            ({"steps": [{"reply": {"end": "never"}}]}, "no provider gives"),
            ({"steps": [{"http": "/v1/running"}]}, "a method and a path"),
            ({"steps": [{"restart": "now"}]}, "kill or stop"),
            ({"model": "openai/gpt-4o"}, "cannot serve 'openai/gpt-4o'"),
            ({"logins": ["glm#2", "kimi"]}, "cannot serve 'kimi'"),
            ({"files": {"../ocean.toml": ""}}, "must not traverse"),
            ({"env": {"HOME": "/"}}, "begin with OCEAN_"),
            ({"write": {"path": "a", "content": ""}}, "a write, a call or steps"),
        ):
            with self.subTest(message), self.assertRaisesRegex(runner.EvalError, message):
                runner.validate_suite({**self.suite, "cases": [{**case, **fields}]})
        with self.assertRaisesRegex(runner.EvalError, "scripted endpoint"):
            runner.validate_candidate(
                {"cases": [case]}, "fake", runner.MODELS["fake"][0], "cli", 30, 0, None)

    def test_a_script_starts_with_the_prompt_and_ends_with_the_turn(self):
        def kinds(*steps):
            return [next(iter(step)) for step in runner.steps_of({"steps": list(steps)})]

        self.assertEqual(kinds({"reply": "x"}), ["turn", "reply", "event"])
        self.assertEqual(kinds({"http": "GET /health"}, {"turn": {}}, {"reply": "x"}),
                         ["http", "turn", "reply", "event"])
        self.assertEqual(kinds({"reply": "x"}, {"turn": {}}, {"reply": "x"}, {"event": {}}),
                         ["turn", "reply", "turn", "reply", "event"])
        self.assertEqual(len(runner.steps_of(self.suite["cases"][0])), 6)

    def test_a_folder_is_a_suite_and_only_leaves_cases_out(self):
        suite = runner.read_suite(runner.FIXTURES / "fixes")
        runner.validate_suite(suite)
        self.assertEqual(len(suite["cases"]), 30)
        for case in suite["cases"]:
            # Which fix it is, and what went wrong without it.
            self.assertTrue(case["id"].startswith(case["fix"].removeprefix("#").zfill(4) + "-"), case["id"])
            self.assertTrue(case["fault"].endswith("."), case["id"])
        options = ("--suite", runner.FIXTURES / "fixes", "--only")
        chosen = [case["id"] for case in suite["cases"][3:5]]
        with patch.object(runner, "execute_turn", side_effect=runner.StepFailed("no")):
            self.assertEqual(self.run_cli(*self.new_run(*options, *chosen)), 1)
        self.assertEqual([result["id"] for result in self.results()], chosen)
        for wrong, message in (
            ((*options, chosen[0], "missing"), "unknown case ID: missing"),
            ((*options, chosen[0], "--repo", self.root), "needs --repo, and no other"),
            (("--suite", runner.FIXTURES / "script.json"), "needs --repo, and no other"),
        ):
            with self.subTest(message), contextlib.redirect_stderr(io.StringIO()) as error:
                self.run_dir = self.root / "refused"
                self.assertEqual(self.run_cli(*self.new_run(*wrong)), 2)
                self.assertIn(message, error.getvalue())

    def test_search_engine_is_recorded_and_passed_to_the_daemon(self):
        for engine in ("native", None):
            self.run_dir = self.root / str(engine)
            options = ("--search-engine", engine) if engine else ()
            with patch.object(runner, "guarded_process", side_effect=runner.EvalError) as daemon:
                self.assertEqual(self.run_cli(*self.new_run(*options)), 2)
            self.assertEqual(daemon.call_args.args[2].get("OCEAN_SEARCH_ENGINE"), engine)
            for name in ("run.json", "results.json"):
                record = runner.read_json(self.run_dir / name)
                record = record.get("candidate", record)
                self.assertEqual(record["search_engine"], engine)

        config = runner.read_json(self.run_dir / "run.json")
        runner.save_json(self.run_dir / "run.json", {**config, "search_engine": "nativ"})
        with contextlib.redirect_stderr(io.StringIO()) as error:
            self.assertEqual(self.run_cli("resume", self.run_dir), 2)
        self.assertIn("unknown search engine: 'nativ'", error.getvalue())

    def play(self, name, cases):
        """Run `cases` with the real daemon and return their results by id."""
        suite = self.root / f"{name}.json"
        suite.write_text(json.dumps({**self.suite, "cases": cases}))
        repo = self.root / f"{name}-repo"
        repo.mkdir()
        runner.git(repo, "init", "--quiet", "--object-format=sha1")
        with (runner.FIXTURES / "smoke.fast-import").open("rb") as seed:
            runner.git(repo, "fast-import", "--quiet", stdin=seed)
        return self.play_suite(name, len(cases), "--suite", str(suite), "--repo", str(repo))

    def play_suite(self, name, cases, *options):
        self.run_dir = self.root / name
        proc = subprocess.run(
            [sys.executable, "-IB", runner.__file__, "run", str(self.run_dir),
             "--daemon", os.environ["OCEAN_EVAL_TEST_DAEMON"], *options],
            text=True, capture_output=True, timeout=30 * cases + 30,
        )
        self.assertTrue((self.run_dir / "results.json").exists(), proc.stderr)
        return {result["id"]: result for result in self.results()}

    def requests(self, case):
        lines = (self.run_dir / case / "requests.jsonl").read_text().splitlines()
        return [json.loads(line) for line in lines]

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_plays_two_rounds_in_each_protocol(self):
        routes = ("xai/grok-4.7", "anthropic/claude-opus-5", "google/gemini-9", "openai-codex/gpt-6.2-sol")
        call = {"name": "bash", "arguments": {"command": "cat answer.txt; echo $((40 + 2))"}}
        cases = [{
            "id": route.split("/")[0], "model": route, "env": {"OCEAN_YOLO": "1"}, "prompt": "Read answer.txt.",
            "steps": [
                {"expect": {"login": route.split("/")[0], "tools": {"has": ["bash", "read"], "lacks": "missing"},
                            "messages.-1.role": "user", "new": {"has": "Read answer.txt."}, "bytes": {"max": 200000}},
                 "reply": {"text": "I look.", "calls": [call]}},
                {"expect": {"start": "unchanged", "messages.-2.text": "I look.", "messages.-2.calls": [call],
                            "messages.-1.role": "tool", "new": {"has": ["pending", "42"]}},
                 "reply": "Done."},
            ],
            "test": ["true"],
        } for route in routes]
        for name, result in self.play("protocols", cases).items():
            with self.subTest(name):
                self.assertEqual(result["status"], "passed", result)
                self.assertEqual(len(self.requests(name)), 2)
                self.assertGreater(result["terminal_event"]["total_tokens"], 0)

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_follows_every_kind_of_step(self):
        cases = runner.read_json(runner.FIXTURES / "script.json")["cases"]
        for name, result in self.play("script", cases).items():
            with self.subTest(name):
                self.assertEqual(result["status"], "passed", result)
        self.assertEqual(len(self.requests("error-then-answer")), 2)
        roles = [message["role"] for message in self.requests("killed-between-steps")[-1]["body"]["messages"]]
        self.assertEqual(roles.count("tool"), 1)

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_shows_no_fault_that_was_fixed(self):
        for name, result in self.play_suite("fixes", 30, "--suite", str(runner.FIXTURES / "fixes")).items():
            with self.subTest(name):
                self.assertEqual(result["status"], "passed", result)

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_that_does_something_else_fails_and_is_told_what(self):
        def case(name, *steps):
            return {"id": name, "prompt": "Do it.", "steps": list(steps), "test": ["true"]}

        read = {"reply": {"calls": [{"name": "read", "arguments": {"path": "answer.txt"}}]}}
        results = self.play("wrong", [
            case("text", read, {"expect": {"new": {"has": "ready"}}, "reply": "Done."}),
            case("no-request", {"reply": "Done."}, {"reply": "Again."}),
            case("one-more-request", read),
            case("status", {"reply": {"status": 400, "body": {"error": {"message": "no"}}}}),
        ])
        for name, message in (
            ("text", 'step 2 .*new is ".*pending.*fails has "ready"'),
            ("no-request", "step 2 .*was not asked.*turn_finished"),
            ("one-more-request", "asked once more"),
            ("status", 'step 2 .*status is "failed", not "completed"'),
        ):
            with self.subTest(name):
                self.assertEqual((results[name]["status"], results[name]["score"]), ("failed", 0))
                self.assertRegex(results[name]["error"], message)

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_searches_with_either_engine_and_keeps_its_tools(self):
        self.grep_case()
        suite = self.root / "suite.json"
        suite.write_text(json.dumps(self.suite))
        repo = self.root / "repo"
        repo.mkdir()
        runner.git(repo, "init", "--quiet", "--object-format=sha1")
        with (runner.FIXTURES / "smoke.fast-import").open("rb") as seed:
            runner.git(repo, "fast-import", "--quiet", stdin=seed)
        tools = []
        for engine, options in (("classic", ()), ("native", ("--search-engine", "native"))):
            self.run_dir = self.root / engine
            proc = subprocess.run(
                [sys.executable, "-IB", runner.__file__, "run", str(self.run_dir),
                 "--daemon", os.environ["OCEAN_EVAL_TEST_DAEMON"],
                 "--suite", str(suite), "--repo", str(repo), *options],
                text=True, capture_output=True, timeout=75,
            )
            logs = "\n".join(path.read_text() for path in self.run_dir.glob("*/daemon.log"))
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr + logs)
            artifacts = self.results()[0]["artifacts"]
            trace = (self.run_dir / artifacts["trace.jsonl"]).read_text().splitlines()
            [result] = [event["result"] for event in map(json.loads, trace)
                        if event["type"] == "tool_call_finished"]
            self.assertIn("answer.txt:1:pending", result["output"])
            self.assertEqual(result["metadata_json"]["search"]["engine"], engine)
            lines = (self.run_dir / artifacts["requests.jsonl"]).read_text().splitlines()
            first, second = (json.loads(line)["body"]["tools"] for line in lines)
            self.assertEqual(first, second)
            tools.append([tool["function"] for tool in first])
        [(classic, native)] = [pair for pair in zip(*tools, strict=True) if pair[0] != pair[1]]
        self.assertEqual((classic["name"], native["name"]), ("grep", "grep"))
        options = [tool["parameters"]["properties"].keys() for tool in (classic, native)]
        self.assertEqual(options[1] - options[0], {"glob", "context", "ignore_case", "output"})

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


class DaemonTurnMessageIdTest(unittest.TestCase):
    def post(self, folder, prompt="go"):
        config = {"model": "m"}
        with patch.object(runner, "mutate", return_value={"session_id": "s", "turn_id": "t"}) as mutate, \
                patch.object(runner, "collect_trace", return_value={}), \
                patch.object(runner, "parse_trace", return_value={}), \
                patch.object(runner, "approve_all"):
            runner.daemon_turn(1, "cu-x", config, "s", Path("/w"), prompt, folder)
        self.assertEqual(mutate.call_args.args[2], "/v1/agent/turns")
        return mutate.call_args.args[3]

    def test_each_turn_sends_a_fresh_message_id_and_a_repost_reuses_it(self):
        with tempfile.TemporaryDirectory() as scratch:
            first = self.post(Path(scratch) / "turn")["message_id"]
            self.assertEqual(str(uuid.UUID(first)), first)
            self.assertEqual(self.post(Path(scratch) / "turn")["message_id"], first)
            self.assertNotEqual(self.post(Path(scratch) / "readback")["message_id"], first)

    def test_a_stored_eval_id_is_replaced_with_a_uuid(self):
        with tempfile.TemporaryDirectory() as scratch:
            folder = Path(scratch) / "turn"
            folder.mkdir()
            (folder / "message_id").write_text("eval-" + "a" * 32)
            sent = self.post(folder)["message_id"]
            uuid.UUID(sent)
            self.assertEqual((folder / "message_id").read_text(), sent)
            self.assertEqual(self.post(folder)["message_id"], sent)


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


class ComputerUseDriverTest(unittest.TestCase):
    def setUp(self):
        doc = runner.read_json(runner.FIXTURES / "computer-use" / "tasks.json")
        self.tasks = {task["id"]: task for task in doc["tasks"]}

    def run_one(self, name, script, elements=None, **options):
        task = self.tasks[name]
        env = runner.StubEnvironment(task, elements)
        outcome = runner.run_task(task, runner.StubAgent({name: script}), env, **options)
        return outcome, runner.classify(outcome)

    def test_check_task_each_type(self):
        with tempfile.TemporaryDirectory() as scratch:
            (Path(scratch) / "sub").mkdir()
            (Path(scratch) / "sub" / "a.txt").write_text("alpha beta")
            page = {"url": "pages/about.html?x=1", "text": "Hello page"}
            cases = [
                ({"type": "file_exists", "path": "sub/a.txt"}, True),
                ({"type": "file_exists", "path": "sub/missing.txt"}, False),
                ({"type": "file_exists", "path": "sub"}, False),
                ({"type": "file_text", "path": "sub/a.txt", "equals": "alpha beta"}, True),
                ({"type": "file_text", "path": "sub/a.txt", "equals": "alpha"}, False),
                ({"type": "file_text", "path": "sub/a.txt", "contains": "beta"}, True),
                ({"type": "file_text", "path": "sub/missing.txt", "contains": "x"}, False),
                ({"type": "page_text", "contains": "Hello"}, True),
                ({"type": "page_text", "contains": "Bye"}, False),
                ({"type": "page_url", "equals": "pages/about.html?x=1"}, True),
                ({"type": "page_url", "equals": "about.html"}, False),
                ({"type": "page_url", "contains": "about.html"}, True),
            ]
            for check, expected in cases:
                with self.subTest(check=check):
                    self.assertIs(runner.check_task(check, scratch, page), expected)

    def test_check_task_rejects_traversal(self):
        with tempfile.TemporaryDirectory() as scratch:
            outside = Path(scratch) / "outside.txt"
            outside.write_text("secret")
            work = Path(scratch) / "work"
            work.mkdir()
            (work / "link.txt").symlink_to(outside)
            for path in ("../outside.txt", "/etc/passwd", "a/../../outside.txt", "link.txt"):
                with self.subTest(path=path), self.assertRaises(runner.EvalError):
                    runner.check_task({"type": "file_exists", "path": path}, work, {})

    def test_success_browser_and_file(self):
        outcome, failure = self.run_one(
            "browse-open-about",
            [{"tool": "click", "target": "About"}],
            {"About": {"url": "pages/about.html", "text": "About us"}},
        )
        self.assertEqual((outcome["check_passed"], outcome["steps"], failure), (True, 1, "none"))
        self.assertIsInstance(outcome["seconds"], float)
        outcome, failure = self.run_one("file-rename", [
            {"tool": "move_file", "path": "old-name.txt", "to": "new-name.txt"}])
        self.assertEqual((outcome["check_passed"], outcome["steps"], failure), (True, 1, "none"))
        outcome, failure = self.run_one("file-create-hello", [
            {"tool": "write_file", "path": "hello.txt", "text": "Hello, Ocean"}])
        self.assertEqual((outcome["check_passed"], failure), (True, "none"))

    def test_wrong_click(self):
        outcome, failure = self.run_one(
            "browse-click-button",
            [{"tool": "click", "target": "decoy"}, {"tool": "done"}],
            {"decoy": {}, "Press": {"text": "Button clicked"}},
        )
        self.assertEqual((outcome["check_passed"], outcome["steps"], failure), (False, 2, "wrong_click"))

    def test_target_not_visible(self):
        outcome, failure = self.run_one("browse-click-button", [{"tool": "click", "target": "ghost"}])
        self.assertEqual(failure, "target_not_visible")

    def test_stall_by_repeating_one_action(self):
        click = {"tool": "click", "target": "decoy"}
        outcome, failure = self.run_one("browse-click-button", [click] * 8, {"decoy": {}})
        self.assertEqual((outcome["steps"], outcome["repeated_action_count"], failure), (3, 3, "stalled"))

    def test_model_error(self):
        outcome, failure = self.run_one("file-create-hello", [RuntimeError("provider said no")])
        self.assertEqual((outcome["steps"], outcome["model_error"], failure), (0, "RuntimeError", "model_error"))
        self.assertNotIn("provider said no", json.dumps(outcome))

    def test_step_budget_exceeded(self):
        budget = self.tasks["file-create-hello"]["step_budget"]
        script = [{"tool": "write_file", "path": "hello.txt", "text": f"try {n}"} for n in range(budget + 3)]
        outcome, failure = self.run_one("file-create-hello", script)
        self.assertEqual((outcome["steps"], failure), (budget, "step_budget_hit"))

    def test_traversing_write_is_a_tool_error(self):
        outcome, failure = self.run_one("file-create-hello", [
            {"tool": "write_file", "path": "../hello.txt", "text": "Hello, Ocean"}, {"tool": "done"}])
        self.assertIn("must not traverse", outcome["last_tool_error"])
        self.assertEqual((outcome["check_passed"], failure), (False, "check_failed"))

    def test_wall_clock_deadline(self):
        class Slow(runner.Agent):
            def step(self, observation):
                time.sleep(5)

        task = self.tasks["file-create-hello"]
        outcome = runner.run_task(task, Slow(), seconds=0.05)
        self.assertTrue(outcome["timed_out"])
        self.assertLess(outcome["seconds"], 2)
        self.assertEqual(runner.classify(outcome), "stalled")

    def test_unscripted_task_ends_check_failed(self):
        task = self.tasks["file-rename"]
        outcome = runner.run_task(task, runner.StubAgent({}))
        self.assertEqual((outcome["steps"], runner.classify(outcome)), (1, "check_failed"))


class ComputerUseScoreTest(unittest.TestCase):
    def outcome(self, **fields):
        base = {
            "check_passed": False, "steps": 3, "step_budget": 10, "timed_out": False,
            "model_error": None, "repeated_action_count": 0, "last_tool_error": None,
        }
        return {**base, **fields}

    def result(self, name, passed, steps, seconds, failure_class, grep_calls=0, shell_searches=0):
        return {
            "id": name, "passed": passed, "steps": steps, "seconds": seconds, "failure_class": failure_class,
            "grep_calls": grep_calls, "shell_searches": shell_searches,
        }

    def test_class_names_are_fixed(self):
        self.assertEqual(runner.FAILURE_CLASSES, (
            "wrong_click", "target_not_visible", "stalled", "model_error",
            "step_budget_hit", "check_failed", "none"))

    def test_each_class(self):
        cases = {
            "none": {"check_passed": True},
            "model_error": {"model_error": "boom"},
            "stalled": {"repeated_action_count": 3},
            "step_budget_hit": {"steps": 10},
            "target_not_visible": {"last_tool_error": "element not found in perception map"},
            "wrong_click": {"last_tool_error": "click landed; no state change"},
            "check_failed": {},
        }
        for expected, fields in cases.items():
            with self.subTest(expected):
                self.assertEqual(runner.classify(self.outcome(**fields)), expected)

    def test_stalled_triggers(self):
        self.assertEqual(runner.classify(self.outcome(timed_out=True)), "stalled")
        self.assertEqual(runner.classify(self.outcome(repeated_action_count=2)), "check_failed")
        self.assertEqual(runner.classify(self.outcome(repeated_action_count=7)), "stalled")

    def test_not_visible_variants(self):
        for text in ("unresolved element e12", "Perception map is empty", "no such element"):
            with self.subTest(text):
                self.assertEqual(runner.classify(self.outcome(last_tool_error=text)), "target_not_visible")

    def test_precedence(self):
        everything = self.outcome(
            model_error="x", timed_out=True, repeated_action_count=5, steps=10,
            last_tool_error="element not found; no state change")
        self.assertEqual(runner.classify({**everything, "check_passed": True}), "none")
        self.assertEqual(runner.classify(everything), "model_error")
        del everything["model_error"]
        self.assertEqual(runner.classify(everything), "stalled")
        everything.update(timed_out=False, repeated_action_count=0)
        self.assertEqual(runner.classify(everything), "step_budget_hit")
        everything["steps"] = 2
        self.assertEqual(runner.classify(everything), "target_not_visible")
        everything["last_tool_error"] = "no state change"
        self.assertEqual(runner.classify(everything), "wrong_click")
        everything["last_tool_error"] = None
        self.assertEqual(runner.classify(everything), "check_failed")

    def test_summarize_empty(self):
        summary = runner.summarize([])
        self.assertEqual(summary["total"], 0)
        self.assertEqual(summary["passed"], 0)
        self.assertEqual(summary["success_rate"], 0)
        self.assertEqual(summary["avg_steps"], 0)
        self.assertEqual(summary["failure_counts"], dict.fromkeys(runner.FAILURE_CLASSES, 0))

    def test_summarize_all_pass_and_all_fail(self):
        passing = [self.result("a", True, 2, 1.0, "none"), self.result("b", True, 4, 2.0, "none")]
        summary = runner.summarize(passing)
        self.assertEqual((summary["success_rate"], summary["avg_steps"], summary["passed"]), (1.0, 3.0, 2))
        self.assertEqual(summary["failure_counts"]["none"], 2)
        failing = [self.result("a", False, 5, 1.0, "stalled"), self.result("b", False, 7, 2.0, "model_error")]
        summary = runner.summarize(failing)
        self.assertEqual((summary["success_rate"], summary["avg_steps"], summary["passed"]), (0.0, 6.0, 0))
        self.assertEqual(summary["failure_counts"]["stalled"], 1)
        self.assertEqual(summary["failure_counts"]["model_error"], 1)

    def test_summarize_rounding(self):
        results = [
            self.result("a", True, 1, 1.0, "none"),
            self.result("b", False, 1, 1.0, "check_failed"),
            self.result("c", False, 2, 1.0, "check_failed"),
        ]
        summary = runner.summarize(results)
        self.assertEqual(summary["success_rate"], 0.3333)
        self.assertEqual(summary["avg_steps"], 1.33)
        self.assertEqual(summary["failure_counts"]["check_failed"], 2)

    def test_render_table_exact(self):
        results = [
            self.result("browser-01", True, 4, 12.34, "none", 3, 0),
            self.result("file-02", False, 15, 60.0, "step_budget_hit", 0, 1),
        ]
        expected = (
            "id          result  steps  grep_calls  shell_searches  seconds  class\n"
            "browser-01  pass    4      3           0               12.3     none\n"
            "file-02     fail    15     0           1               60.0     step_budget_hit\n"
            "passed 1/2  success_rate 50.0%  avg_steps 9.50\n"
            "search_engine native  grep_calls 3 (avg 1.50)  shell_searches 1 (avg 0.50)\n"
            "wrong_click: 0\n"
            "target_not_visible: 0\n"
            "stalled: 0\n"
            "model_error: 0\n"
            "step_budget_hit: 1\n"
            "check_failed: 0\n"
            "none: 1\n"
        )
        self.assertEqual(runner.render_table(runner.summarize(results, "native"), results), expected)

    def test_render_table_empty(self):
        text = runner.render_table(runner.summarize([]), [])
        self.assertTrue(text.startswith(
            "id  result  steps  grep_calls  shell_searches  seconds  class\n"
            "passed 0/0  success_rate 0.0%  avg_steps 0.00\n"
            "search_engine default  grep_calls 0 (avg 0.00)  shell_searches 0 (avg 0.00)\n"
        ))

    def test_summarize_totals_and_averages_of_searches(self):
        summary = runner.summarize([
            self.result("a", True, 1, 1.0, "none", 2, 1),
            self.result("b", True, 1, 1.0, "none", 1, 0),
            self.result("c", True, 1, 1.0, "none", 0, 0),
        ], "classic")
        self.assertEqual((summary["grep_calls"], summary["shell_searches"]), (3, 1))
        self.assertEqual((summary["avg_grep_calls"], summary["avg_shell_searches"]), (1.0, 0.33))
        self.assertEqual(summary["search_engine"], "classic")
        self.assertEqual(runner.result_row({
            "id": "x", "steps": 1, "seconds": 1.0, "check_passed": True, "grep_calls": 2, "shell_searches": 1,
        })["shell_searches"], 1)


class ComputerUseCliTest(unittest.TestCase):
    def invoke(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = runner.main(["computer-use", *argv])
        return code, out.getvalue(), err.getvalue()

    def test_stub_prints_table_and_exits_zero(self):
        code, out, _err = self.invoke("--agent", "stub")
        self.assertEqual(code, 0)
        self.assertEqual(out.splitlines()[0].split(), ["id", "result", "steps", "grep_calls", "shell_searches", "seconds", "class"])
        self.assertIn("success_rate", out)
        self.assertIn("avg_steps", out)
        for name in runner.FAILURE_CLASSES:
            self.assertIn(f"\n{name}: ", out)
        self.assertRegex(out, r"file-create-hello\s+pass")

    def test_stub_only_and_out_directory(self):
        with tempfile.TemporaryDirectory() as scratch:
            target = Path(scratch) / "result"
            code, out, _err = self.invoke("--only", "file-rename", "browse-two-hops", "--out", str(target))
            self.assertEqual(code, 0)
            self.assertEqual((target / "table.txt").read_text(), out)
            summary = runner.read_json(target / "summary.json")
            self.assertEqual((summary["total"], summary["passed"]), (2, 1))
            self.assertEqual(
                sorted(path.name for path in (target / "tasks").iterdir()),
                ["browse-two-hops.json", "file-rename.json"],
            )
            self.assertTrue(runner.read_json(target / "tasks" / "file-rename.json")["passed"])

    def test_unknown_only_id_is_rejected(self):
        code, out, err = self.invoke("--only", "no-such-task")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("unknown task ID", err)

    def test_daemon_requires_daemon_path(self):
        code, out, err = self.invoke("--agent", "daemon", "--model", "m")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("--agent daemon requires --daemon", err)

    def test_daemon_requires_model(self):
        code, _out, err = self.invoke("--agent", "daemon", "--daemon", sys.executable)
        self.assertEqual(code, 2)
        self.assertIn("requires --model", err)

    def test_daemon_rejects_bad_endpoint(self):
        code, _out, err = self.invoke(
            "--agent", "daemon", "--daemon", sys.executable, "--model", "m", "--endpoint", "file:///x",
        )
        self.assertEqual(code, 2)
        self.assertIn("--endpoint", err)

    def test_parse_trace_and_page_state(self):
        events = [
            {"type": "tool_call_started", "call": {"id": "a", "name": "browser_click", "args_json": {"x": 1}}},
            {"type": "tool_call_finished", "call_id": "a", "result": {"ok": False, "output": "element not found"}},
            {"type": "tool_call_started", "call": {"id": "b", "name": "browser_click", "args_json": {"x": 1}}},
            {"type": "tool_call_started", "call": {"id": "c", "name": "browser_eval_js", "args_json": {}}},
            {"type": "tool_call_finished", "call_id": "c", "result": {
                "ok": True, "output": 'result: {"url": "file:///p/about.html", "text": "About"}'}},
        ]
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "trace.jsonl"
            path.write_text("".join(json.dumps(event) + "\n" for event in events))
            trace = runner.parse_trace(path)
        self.assertEqual((trace["steps"], trace["repeated_action_count"]), (3, 2))
        self.assertEqual(trace["last_tool_error"], "element not found")
        self.assertEqual(
            runner.parse_page_state(trace["finished"]), {"url": "file:///p/about.html", "text": "About"},
        )
        self.assertIsNone(runner.parse_page_state([]))

    def test_parse_trace_counts_grep_calls_and_shell_searches(self):
        def call(name, **args):
            return [
                {"type": "tool_call_started", "call": {"id": str(len(calls)), "name": name, "args_json": args}},
                {"type": "tool_call_finished", "call_id": str(len(calls)), "result": {"ok": True, "output": ""}},
            ]
        calls = []
        for name, args in [
            ("bash", {"command": "rg foo | head"}),
            ("grep", {"pattern": "foo"}),
            ("bash", {"command": "cd src && git -C . grep -n foo"}),
            ("bash", {"command": "cat a.txt | sort && find . -name '*.rs'"}),
            ("bash", {"command": "ls -la; echo 'rg is | grep'"}),
            ("bash", {"command": "FOO=1 xargs -n1 ag foo"}),
            ("bash", {"command": "git status && git log"}),
            ("read_file", {"command": "grep foo"}),
        ]:
            calls.extend(call(name, **args))
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "trace.jsonl"
            path.write_text("".join(json.dumps(event) + "\n" for event in calls))
            trace = runner.parse_trace(path)
        self.assertEqual((trace["grep_calls"], trace["shell_searches"]), (1, 4))

    def test_parse_trace_one_grep_and_one_rg_pipe(self):
        events = [
            {"type": "tool_call_started", "call": {"id": "a", "name": "bash", "args_json": {"command": "rg foo | head"}}},
            {"type": "tool_call_started", "call": {"id": "b", "name": "grep", "args_json": {"pattern": "foo"}}},
        ]
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "trace.jsonl"
            path.write_text("".join(json.dumps(event) + "\n" for event in events))
            trace = runner.parse_trace(path)
        self.assertEqual((trace["shell_searches"], trace["grep_calls"]), (1, 1))


if __name__ == "__main__":
    unittest.main()
