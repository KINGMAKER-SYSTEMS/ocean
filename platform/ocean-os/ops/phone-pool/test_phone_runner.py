"""The phone action runner: exact docker exec argv, stdin streaming, timeouts
and output caps. Real child processes stand in for docker (a tiny Python
script as the command prefix), so the bounds are tested for real, without
Docker. A fake runner covers ``perform``.

Run from platform/ocean-os:
    python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'
"""

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import phone_actions as actions  # noqa: E402
from phone_actions import ActionPlan, Device, PoolError  # noqa: E402
import phone_runner  # noqa: E402

DEVICE = Device("127.0.0.1:5555", 720, 1280)

# Stands in for `docker`: behaviour is picked by the step's last argument.
FAKE_DOCKER = r"""
import sys, time
mode = sys.argv[-1]
if mode == "echo-argv":
    sys.stdout.write("\x00".join(sys.argv[1:]))
elif mode == "stdin":
    sys.stdout.buffer.write(sys.stdin.buffer.read())
elif mode == "flood":
    sys.stdout.buffer.write(b"x" * 100000)
elif mode == "sleep":
    time.sleep(30)
elif mode == "fail":
    sys.stderr.write("secret device text")
    sys.exit(3)
elif mode.startswith("log:"):
    with open(mode[4:], "a") as log:
        log.write("cleanup\n")
elif mode == "inner-timeout":
    sys.exit(124)
else:
    sys.stdout.write(mode)
"""


def plan(*modes, cap=1024, timeout=10.0, stdin_path=None, cleanup=()):
    steps = tuple(("adb", "-s", "127.0.0.1:5555", mode) for mode in modes)
    return ActionPlan("test", steps, "none", cap, timeout, stdin_path, False, (None,) * len(steps), len(steps) - 1,
                      tuple(("adb", "-s", "127.0.0.1:5555", mode) for mode in cleanup))


class DockerExecRunnerTests(unittest.TestCase):
    def setUp(self):
        self.runner = phone_runner.DockerExecRunner((sys.executable, "-c", FAKE_DOCKER))

    def test_argv_exact(self):
        runner = phone_runner.DockerExecRunner(("docker", "--context", "colima-ocean-phones"))
        self.assertEqual(
            runner.argv("cid-view", ("adb", "-s", "127.0.0.1:5555", "shell", "input", "tap", "1", "2"), 15.0),
            ["docker", "--context", "colima-ocean-phones", "exec", "cid-view",
             "timeout", "--kill-after=2", "15", "adb", "-s", "127.0.0.1:5555", "shell", "input", "tap", "1", "2"],
        )
        self.assertEqual(runner.argv("cid-view", ("adb",), 0.2, interactive=True)[3:6], ["exec", "--interactive", "cid-view"])

    def test_runs_steps_in_order_and_returns_every_output(self):
        self.assertEqual(self.runner.run("cid-view", plan("first", "second")), [b"first", b"second"])
        [out] = self.runner.run("cid-view", plan("echo-argv"))
        argv = out.split(b"\x00")
        self.assertEqual(argv[:5], [b"exec", b"cid-view", b"timeout", b"--kill-after=2", b"10"])

    def test_streams_stdin_file_to_the_last_step(self):
        with tempfile.TemporaryDirectory() as scratch:
            apk = Path(scratch) / "a.apk"
            apk.write_bytes(b"PK\x03\x04" * 1000)
            self.assertEqual(self.runner.run("cid-view", plan("stdin", cap=10_000, stdin_path=str(apk))), [b"PK\x03\x04" * 1000])

    def test_only_the_result_step_gets_the_large_cap(self):
        with self.assertRaises(PoolError) as caught:
            self.runner.run("cid-view", plan("flood", "small", cap=1_000_000))
        self.assertEqual(caught.exception.code, "output_too_large")
        self.assertEqual(self.runner.run("cid-view", plan("small", "flood", cap=1_000_000))[1], b"x" * 100000)

    def test_cleanup_runs_after_success_and_after_failure(self):
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "log"
            self.runner.run("cid-view", plan("ok", cleanup=[f"log:{log}"]))
            with self.assertRaises(PoolError):
                self.runner.run("cid-view", plan("fail", "never", cleanup=[f"log:{log}"]))
            # A failing cleanup step is swallowed; the original error still surfaces.
            with self.assertRaises(PoolError) as caught:
                self.runner.run("cid-view", plan("inner-timeout", cleanup=["fail"]))
            self.assertEqual(caught.exception.code, "action_timeout")
            self.assertEqual(log.read_text(), "cleanup\ncleanup\n")

    def test_output_over_the_cap_is_killed_and_refused(self):
        with self.assertRaises(PoolError) as caught:
            self.runner.run("cid-view", plan("flood", cap=1000))
        self.assertEqual((caught.exception.status, caught.exception.code), (502, "output_too_large"))

    def test_host_timeout_kills_a_hung_exec(self):
        original = phone_runner.HOST_GRACE_SECONDS
        phone_runner.HOST_GRACE_SECONDS = 0.0
        try:
            with self.assertRaises(PoolError) as caught:
                self.runner.run("cid-view", plan("sleep", timeout=0.3))
        finally:
            phone_runner.HOST_GRACE_SECONDS = original
        self.assertEqual((caught.exception.status, caught.exception.code), (504, "action_timeout"))

    def test_in_container_timeout_exit_code_is_a_timeout(self):
        with self.assertRaises(PoolError) as caught:
            self.runner.run("cid-view", plan("inner-timeout"))
        self.assertEqual(caught.exception.code, "action_timeout")

    def test_failure_never_carries_stderr_text(self):
        with self.assertRaises(PoolError) as caught:
            self.runner.run("cid-view", plan("fail"))
        self.assertEqual((caught.exception.status, caught.exception.code), (502, "action_failed"))
        self.assertNotIn("secret", caught.exception.message)

    def test_missing_docker_binary_is_runtime_unavailable(self):
        runner = phone_runner.DockerExecRunner(("/nonexistent/docker-xyz",))
        with self.assertRaises(PoolError) as caught:
            runner.run("cid-view", plan("x"))
        self.assertEqual((caught.exception.status, caught.exception.code), (503, "runtime_unavailable"))


class FakeRunner:
    """Records (target, plan) and answers with canned per-step outputs."""

    def __init__(self, answer=()):
        self.answer = answer
        self.calls = []

    def run(self, target, plan):
        self.calls.append((target, plan))
        return self.answer


class PerformTests(unittest.TestCase):
    def test_perform_builds_runs_and_parses(self):
        runner = FakeRunner([b"Physical size: 720x1280\n"])
        self.assertEqual(phone_runner.perform(runner, "cid-view", DEVICE, "screen_size"), {"width": 720, "height": 1280})
        [(target, sent)] = runner.calls
        self.assertEqual((target, sent.steps), ("cid-view", (("adb", "-s", "127.0.0.1:5555", "shell", "wm", "size"),)))

    def test_invalid_action_never_reaches_the_runner(self):
        runner = FakeRunner()
        with self.assertRaises(PoolError):
            phone_runner.perform(runner, "cid-view", DEVICE, "tap", {"x": "1; reboot", "y": 1})
        self.assertEqual(runner.calls, [])

    def test_bad_output_is_refused(self):
        with self.assertRaises(PoolError) as caught:
            phone_runner.perform(FakeRunner([b"not a png"]), "cid-view", DEVICE, "screenshot")
        self.assertEqual(caught.exception.code, "bad_output")


if __name__ == "__main__":
    unittest.main()
