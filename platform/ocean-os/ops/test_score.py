"""The score of a daemon, and the comparison of two."""

import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import tempfile
import textwrap
import time
import unittest
from unittest.mock import patch

import ocean_eval
import score


class ScoreTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.suite = self.root / "suite"
        self.suite.mkdir()

    def run_cli(self, *argv):
        out, error = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(error):
            code = ocean_eval.main(list(map(str, argv)))
        return code, out.getvalue() + error.getvalue()

    def measure(self, runner, *cases):
        """The score of `cases`, played by a `runner` of these lines instead of the real one."""
        for case in cases:
            (self.suite / f"{case}.json").touch()
        daemon = self.root / "daemon"
        daemon.write_text("#!/bin/sh\necho ocean-daemon 0123456789ab\n")
        daemon.chmod(0o755)
        path = self.root / "runner.py"
        path.write_text("import json, pathlib, sys, time\nrun, case = pathlib.Path(sys.argv[-3]), sys.argv[-1]\n"
                        + textwrap.dedent(runner))
        return score.measure(path, daemon, self.suite)

    def test_a_score_holds_what_each_case_took(self):
        result = self.measure('''
            if case == "broken":
                sys.exit(2)
            (run / case).mkdir(parents=True)
            (run / case / "requests.jsonl").write_text('{"bytes": 100}\\n{"bytes": 150}\\n')
            result = {"good": {"status": "passed"}, "slow": {"status": "timeout", "error": "too long"},
                      "wrong": {"status": "failed", "test_exit_code": 1}}[case]
            (run / "results.json").write_text(json.dumps({"cases": [result]}))
        ''', "wrong", "slow", "good", "broken")
        took = {"rounds": 2, "bytes": 250}
        self.assertEqual(result["cases"], {
            "broken": {"status": "error", "rounds": 0, "bytes": 0, "error": "the case did not run"},
            "good": {"status": "passed", **took},
            "slow": {"status": "timeout", **took, "error": "too long"},
            "wrong": {"status": "failed", **took, "error": "its test ended with 1"},
        })
        self.assertEqual((result["passed"], result["rounds"], result["bytes"]), (1, 6, 750))
        self.assertEqual((result["revision"], len(result["daemon_sha256"])), ("0123456789ab", 64))

    def test_a_few_cases_run_side_by_side(self):
        cases = [f"case-{n}" for n in range(2 * score.AT_ONCE)]
        for folder in ("started", "done"):
            (self.root / folder).mkdir()
        # The first ones wait for each other, so one after the other they would never end.
        with patch.object(score, "SECONDS", 60):
            result = self.measure(f'''
                started, done = (pathlib.Path({str(self.root)!r}) / name for name in ("started", "done"))
                (started / case).touch()
                while len(list(started.iterdir())) < {score.AT_ONCE}:
                    time.sleep(0.01)
                finished = len(list(done.iterdir()))
                running = len(list(started.iterdir())) - finished
                run.mkdir()
                result = {{"status": "passed" if running <= {score.AT_ONCE} else "failed", "error": f"{{running}} at once"}}
                (run / "results.json").write_text(json.dumps({{"cases": [result]}}))
                (done / case).touch()
            ''', *cases)
        self.assertEqual(result["passed"], len(cases), result)

    def test_a_case_that_took_too_long_is_played_once_more_alone(self):
        with patch.object(score, "SECONDS", 60):
            result = self.measure('''
                run.mkdir()
                alone = run.parent.name == "alone"
                running = run.parent / "running"
                if alone:
                    running.touch(exist_ok=False)
                    time.sleep(0.2)
                    running.unlink()
                status = "passed" if case == "quick" or alone and case.startswith("slow") else "timeout"
                (run / "results.json").write_text(json.dumps({"cases": [{"status": status, "error": str(alone)}]}))
            ''', "hangs", "quick", "slow-1", "slow-2")
        self.assertEqual({name: case["status"] for name, case in result["cases"].items()},
                         {"hangs": "timeout", "quick": "passed", "slow-1": "passed", "slow-2": "passed"})
        self.assertEqual(result["cases"]["hangs"]["error"], "True")

    def test_without_time_for_a_second_try_a_slow_case_is_unfinished(self):
        with patch.object(score, "SECONDS", 3):
            result = self.measure('''
                if run.parent.name == "alone":
                    time.sleep(60)
                run.mkdir()
                (run / "results.json").write_text('{"cases": [{"status": "timeout", "error": "too long"}]}')
            ''', "slow")
        self.assertEqual(result["cases"]["slow"]["status"], "unfinished")
        self.assertIn("it took too long", result["cases"]["slow"]["error"])

    def test_the_time_for_a_score_ends(self):
        cases = [f"case-{n}" for n in range(score.AT_ONCE + 2)]
        start = time.monotonic()
        with patch.object(score, "SECONDS", 1):
            result = self.measure("time.sleep(60)", *cases)
        self.assertLess(time.monotonic() - start, 30)
        self.assertEqual({case["status"] for case in result["cases"].values()}, {"unfinished"})
        self.assertEqual(sorted(result["cases"]), cases)

    def test_a_score_only_reports(self):
        case = {"status": "failed", "rounds": 1, "bytes": 5, "error": "step 2 (reply): no"}
        result = {"schema": 1, "revision": "abc", "passed": 0, "rounds": 1, "bytes": 5, "cases": {"one": case}}
        with patch.object(score, "measure", return_value=result):
            code, out = self.run_cli("score", self.root / "score.json", "--daemon", "ocean-daemon")
        self.assertEqual(code, 0)
        self.assertIn("abc: 0 of 1 old faults", out)
        self.assertIn("- one failed: step 2 (reply): no", out)
        self.assertEqual(score.read_score(self.root / "score.json"), result)

    def compare(self, accepted="", **cases):
        """`ocean_eval.py compare` of a score of three cases with one in which `cases` differ."""
        before = {name: {"status": "passed", "rounds": 10, "bytes": 1000} for name in ("one", "two", "three")}
        before["three"].update(status="failed", error="as ever")
        after = {**before, **{name: {**before.get(name, {}), **case} for name, case in cases.items() if case}}
        after = {name: case for name, case in after.items() if cases.get(name, True)}
        for name, rows in (("old", before), ("new", after)):
            (self.root / f"{name}.json").write_text(json.dumps({
                "schema": 1, "revision": name, "passed": 0, "rounds": 0, "bytes": 0, "cases": rows,
            }))
        (self.root / "accepted.toml").write_text(accepted)
        with patch.object(score, "ACCEPTED", self.root / "accepted.toml"):
            return self.run_cli("compare", self.root / "old.json", self.root / "new.json")

    def test_one_lost_case_is_worse(self):
        code, out = self.compare(two={"status": "failed", "error": "step 3 (reply): no"})
        self.assertEqual(code, 1)
        self.assertIn("- two passed before, now failed: step 3 (reply): no\n", out)
        code, out = self.compare(two=None)
        self.assertEqual(code, 1)
        self.assertIn("- two passed before, now gone", out)

    def test_over_a_tenth_more_is_worse(self):
        self.assertEqual(self.compare(one={"rounds": 11, "bytes": 1100})[0], 0)
        for grown, sentence in (
            ({"rounds": 12}, "- one takes 12 requests, before 10.\n"),
            ({"bytes": 1101}, "- one takes 1,101 bytes, before 1,000.\n"),
        ):
            code, out = self.compare(one=grown)
            self.assertEqual(code, 1)
            self.assertIn(sentence, out)

    def test_what_failed_before_or_is_new_or_better_is_not_worse(self):
        code, out = self.compare(
            one={"rounds": 5, "bytes": 10}, three={"rounds": 90}, four={"status": "failed", "error": "no"})
        self.assertEqual((code, out.splitlines()[-1]), (0, "Not worse."))

    def test_a_case_that_was_not_measured_is_neither_lost_nor_fine(self):
        unfinished = {"status": "unfinished", "error": "the score ended"}
        code, out = self.compare(two=unfinished)
        self.assertEqual((code, out.splitlines()[-1]), (2, "No verdict."))
        self.assertIn("- two was not measured: passed before, now unfinished (the score ended)\n", out)
        # A fault that did not stay away before cannot come back.
        self.assertEqual(self.compare(three=unfinished)[0], 0)
        # Whatever else is unknown, a lost case is worse.
        code, out = self.compare(one={"status": "failed", "error": "no"}, two=unfinished)
        self.assertEqual((code, out.splitlines()[-1]), (1, "Worse."))
        self.assertIn("- two was not measured", out)

        # The reason is that of the case without a result, and of the new one when both have none.
        for now, why in (({"status": "passed"}, "the score ended"),
                         ({"status": "failed", "error": "no"}, "the score ended"),
                         ({"status": "unfinished", "error": "it took too long"}, "it took too long")):
            old, new = ({"revision": "old", "cases": {"two": {"rounds": 1, "bytes": 1, **two}}}
                        for two in (unfinished, now))
            self.assertEqual(score.compare(old, new, []),
                             ([], [f"two was not measured: unfinished before, now {now['status']} ({why})"]))

    def test_a_wanted_change_is_accepted_against_the_score_it_was_written_for(self):
        grown = {"one": {"bytes": 1200}, "two": {"status": "failed", "error": "no"}}

        def line(what, since="old"):
            return f'[[accepted]]\nsince = "{since}"\nreason = "Wanted."\n{what}\n'

        lost = line('case = "two"\nlost = true')
        for accepted, code in (
            (lost + line('case = "one"\nbytes = 20'), 0),
            (lost + line("bytes = 20"), 0),
            (lost + line("bytes = 19"), 1),
            (lost + line("rounds = 20"), 1),
            (lost + line('case = "two"\nbytes = 20'), 1),
            (lost + line("bytes = 20", since="older"), 1),
            (line("bytes = 20"), 1),
        ):
            with self.subTest(accepted):
                self.assertEqual(self.compare(accepted, **grown)[0], code)

    def test_a_line_without_a_reason_or_a_place_is_refused(self):
        for line in (
            'since = "old"\nbytes = 20',
            'reason = "Wanted."\nbytes = 20',
            'since = "old"\nreason = "Wanted."',
            'since = "old"\nreason = "Wanted."\nlost = true',
            'since = "old"\nreason = "Wanted."\nseconds = 20',
        ):
            with self.subTest(line):
                code, out = self.compare(f"[[accepted]]\n{line}\n")
                self.assertEqual(code, 2)
                self.assertIn("a line needs since, reason", out)

    def test_the_committed_lines_can_be_read(self):
        score.read_accepted()
        # The example in the comment is a line that works.
        text = score.ACCEPTED.read_text()
        example = text[text.index("[[accepted]]"):].replace("#   ", "")
        (self.root / "accepted.toml").write_text(example)
        with patch.object(score, "ACCEPTED", self.root / "accepted.toml"):
            [line] = score.read_accepted()
        self.assertEqual(line["bytes"], 25)
        self.assertIn(line["case"], {path.stem for path in score.FIXES.glob("*.json")})

    def compare_recordings(self, change, recordings="same"):
        """Of two results of `ocean-turn-replay`, the new one with `change` in its first job."""
        case = {"status": "passed", "rounds": 10, "bytes": 1000, "definitions": 300, "results": 400, "reused": 900,
                "not_called": 0, "requests": [[1000, 300, 400, 900]]}
        gone = {"status": "failed", "rounds": 0, "bytes": 0, "error": "this build cannot play it"}
        cases = {"chat-001": case, "job-001": case, "job-002": case, "job-003": gone}
        for name, rows, of in (("old", cases, "same"), ("new", {**cases, "job-001": {**case, **change}}, recordings)):
            (self.root / f"{name}.json").write_text(json.dumps({
                "schema": 1, "revision": name, "recordings": of, "passed": 3, "rounds": 30, "bytes": 3000, "cases": rows,
            }))
        return self.run_cli("compare", self.root / "old.json", self.root / "new.json")

    def test_two_replays_are_shown_side_by_side(self):
        code, out = self.compare_recordings({"bytes": 800, "definitions": 100, "reused": 700})
        self.assertEqual(code, 0)
        self.assertIn("Before old: 3 of 4 recorded chats play to their end, 30 requests, 3,000 bytes\n", out)
        self.assertIn(textwrap.dedent("""
            | 1 chats | before | now | |
            |---|---:|---:|---:|
            | requests | 10 | 10 | +0.0% |
            """), out)
        for line in ("| 2 jobs | before | now | |", "| bytes | 2,000 | 1,800 | -10.0% |",
                     "| of them tool definitions | 600 | 400 | -33.3% |",
                     "| calls of tools that the build does not have | 0 | 0 |  |"):
            self.assertIn(f"\n{line}\n", out)

    def test_a_request_that_no_cache_can_reuse_is_worse(self):
        code, out = self.compare_recordings({"reused": 0})
        self.assertEqual(code, 1)
        self.assertIn("- job-001 takes 1,000 bytes that no cache can have, before 100.\n", out)
        self.assertNotIn("job-002", out)

    def test_only_the_same_recordings_are_compared(self):
        code, out = self.compare_recordings({}, recordings="others")
        self.assertEqual(code, 2)
        self.assertIn("not about the same cases", out)

    @unittest.skipUnless(os.environ.get("OCEAN_EVAL_TEST_DAEMON"), "requires a local daemon build")
    def test_real_daemon_is_scored(self):
        cases = ("2589-message-sent-twice", "7a9d36df-commit-between-turns")
        for case in cases:
            shutil.copy(score.FIXES / f"{case}.json", self.suite)
        result = score.measure(ocean_eval.__file__, Path(os.environ["OCEAN_EVAL_TEST_DAEMON"]), self.suite)
        self.assertEqual(result["passed"], 2, result)
        self.assertEqual(sorted(result["cases"]), sorted(cases))
        for case in result["cases"].values():
            self.assertGreaterEqual(case["rounds"], 2)
            # The system prompt and the tools alone are more than this.
            self.assertGreater(case["bytes"], 5_000 * case["rounds"])


if __name__ == "__main__":
    unittest.main()
