#!/usr/bin/env python3
"""Exercise the updater with fixture-only build, network, and service commands."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import unittest

SOURCE = Path(__file__).with_name("update-ocean-daemon.sh")
TARGET = "1" * 40
PREVIOUS = "2" * 40


def check(name, conclusion="success", status="completed"):
    return {"name": name, "status": status, "conclusion": conclusion}


BUILD_SCOPE = check("Build scope")
BUILD_OCEAN = check("Build Ocean")
BUILD_SURFACE = check("Build Surface", "skipped")

MOCK = r"""
import json
import os
from pathlib import Path
import sys
import time

home = Path(os.environ["OCEAN_UPDATE_FIXTURE_HOME"])
libexec = home / ".local/libexec/ocean-daemon"
fixture = json.loads((home / "fixture.json").read_text())
name = Path(sys.argv[0]).name
args = sys.argv[1:]
selected = (libexec / "current").resolve().name.removeprefix("ocean-daemon-")
running = home / "running"
with (home / "calls").open("a") as log:
    log.write(json.dumps([name, selected, *args]) + "\n")

if name == "git":
    if args[2] == "rev-parse" and args[-1] in ("HEAD", "origin/main"):
        print("1" * 40)
    elif args[2] not in ("rev-parse", "fetch", "checkout", "status"):
        sys.exit(98)
elif name == "cargo":
    dest = Path(args[args.index("--target-dir") + 1]) / "release/ocean-daemon"
    dest.parent.mkdir(parents=True)
    dest.write_text("#!/bin/sh\nprintf '%s\\n' 111111111111\n")
    dest.chmod(0o755)
elif name == "launchctl":
    if args[0] == "kickstart":
        mode = fixture["promotion"] if selected.startswith("1") else fixture["recovery"]
        if mode == "kickstart":
            running.write_text("")
            sys.exit(23)
        running.write_text(selected[:12])
        if mode == "kickstart-serving":
            sys.exit(23)
    elif args[0] != "print":
        sys.exit(98)
elif name == "curl":
    url = args[-1]
    if url.startswith("https://api.github.com/") and url.endswith(
        "/commits/" + "1" * 40 + "/check-runs?per_page=100"
    ):
        print(json.dumps({"check_runs": fixture["checks"]}))
    elif url.endswith(("/metrics", "/v1/requests")):
        endpoint = "metrics" if url.endswith("/metrics") else "requests"
        polls = sum(call[-1].endswith("/metrics") for call in
                    map(json.loads, (home / "calls").read_text().splitlines()))
        phase = "locked" if (libexec / ".install-lock").exists() else str(polls)
        observation = fixture["activity"].get(phase, fixture["activity"].get("default", {}))
        delay = observation.get(endpoint + "_delay", 0)
        limit = float(args[args.index("-m") + 1])
        time.sleep(min(delay, limit))
        if delay >= limit:
            sys.exit(28)
        value = observation.get(endpoint, "ocean_turns_in_flight 0" if endpoint == "metrics"
                                else json.dumps({"ok": True, "requests": []}))
        if value is None:
            sys.exit(22)
        print(value, end="\n" + str(observation.get(endpoint + "_status", 200)))
    elif url.endswith(("/health", "/ready")):
        rev = running.read_text()
        if not rev:
            sys.exit(22)
        mode = fixture["promotion"] if rev.startswith("1") else fixture["recovery"]
        endpoint = url.rsplit("/", 1)[-1]
        if mode == "stale-" + endpoint:
            rev = "3" * 12
        print(json.dumps({"ok": mode != endpoint, "rev": rev}))
    else:
        sys.exit(98)
else:
    sys.exit(98)
"""


class UpdaterFixture(unittest.TestCase):
    def run_update(self, checks, promotion="success", recovery="success", activity=None, idle_wait=5):
        with tempfile.TemporaryDirectory(prefix="ocean-daemon-update-") as tmp:
            home = Path(tmp)
            script = home / SOURCE.name
            script.write_text(re.sub(
                r"(?<=\$)HOME\b|(?<=\$\{)HOME\b", "OCEAN_UPDATE_FIXTURE_HOME", SOURCE.read_text()
            ))
            repo = home / "dev/ocean"
            (repo / ".git").mkdir(parents=True)
            (repo / "platform/ocean-os").mkdir(parents=True)
            libexec = home / ".local/libexec/ocean-daemon"
            libexec.mkdir(parents=True)
            previous_bin = libexec / f"ocean-daemon-{PREVIOUS}"
            previous_bin.touch(mode=0o755)
            current = libexec / "current"
            current.symlink_to(previous_bin.name)
            (home / "running").write_text(PREVIOUS[:12])
            (home / "fixture.json").write_text(json.dumps({
                "checks": checks, "promotion": promotion, "recovery": recovery,
                "activity": activity or {},
            }))
            mocks = home / ".cargo/bin"
            mocks.mkdir(parents=True)
            for name in ("git", "cargo", "launchctl", "curl"):
                path = mocks / name
                path.write_text(f"#!{sys.executable}\n" + MOCK)
                path.chmod(0o755)
            timeout = mocks / "timeout"
            timeout.write_text('#!/bin/sh\nshift\nexec "$@"\n')
            timeout.chmod(0o755)

            env = {key: value for key, value in os.environ.items()
                   if not key.startswith("OCEAN_UPDATE_") and key != "GITHUB_TOKEN"}
            env["OCEAN_UPDATE_FIXTURE_HOME"] = str(home)
            env["OCEAN_UPDATE_HEALTH_TIMEOUT"] = "2"
            env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = str(idle_wait)
            started = time.monotonic()
            completed = subprocess.run(
                ["/bin/bash", str(script)], env=env, capture_output=True, text=True, timeout=20
            )
            self.elapsed = time.monotonic() - started
            self.running = (home / "running").read_text()
            self.calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
            self.status = json.loads((libexec / "update/state.json").read_text())
            self.selected = current.resolve().name
            self.rejected = (libexec / "update/rejected" / TARGET).exists()
            self.assertTrue(previous_bin.exists())
            self.assertFalse((libexec / ".install-lock").exists())
            self.assertFalse((libexec / "update/.lock").exists())
            return completed

    def test_missing_or_incomplete_required_checks_prevent_build(self):
        for checks in ([BUILD_SCOPE], [BUILD_SCOPE, BUILD_OCEAN], [BUILD_SCOPE, BUILD_SURFACE],
                       [BUILD_OCEAN, check("Build Surface", None, "in_progress")]):
            with self.subTest(checks=checks):
                result = self.run_update(checks)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], "checks-pending")
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertFalse(any(call[0] in ("cargo", "launchctl") for call in self.calls))

    def test_unsuccessful_required_checks_prevent_build(self):
        for conclusion in ("failure", "cancelled", "neutral"):
            with self.subTest(conclusion=conclusion):
                result = self.run_update([BUILD_OCEAN, check("Build Surface", conclusion)])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], "checks-failed")
                self.assertFalse(any(call[0] in ("cargo", "launchctl") for call in self.calls))

    def test_successful_and_skipped_required_checks_allow_promotion(self):
        result = self.run_update([BUILD_SCOPE, BUILD_OCEAN, BUILD_SURFACE])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assertEqual(self.selected, f"ocean-daemon-{TARGET}")

    @staticmethod
    def requests(*states):
        return json.dumps({"ok": True, "requests": [
            {"request_id": f"request-{i}", "state": state,
             **({"session_id": "session-a"} if i == 0 else {})}
            for i, state in enumerate(states)
        ]})

    def assert_idle_skip(self, activity, reason="busy-after-wait", idle_wait=1):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE],
                                 activity=activity, idle_wait=idle_wait)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], reason)
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertEqual(self.running, PREVIOUS[:12])
        self.assertFalse(self.rejected)
        self.assertFalse(any(call[0] == "launchctl" and call[2] != "print"
                             for call in self.calls))
        return result

    def test_busy_requests_progress_to_terminal_before_restart(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity={
            "1": {"requests": self.requests("queued", "running", "waiting_for_permission", "cancelling")},
            "default": {"requests": self.requests("cancelled", "completed", "errored")},
        })
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assertIn('executing=0 nonterminal=4 sessions=["session-a"] missing_session_id=3', result.stderr)
        probes = [call for call in self.calls if call[-1].endswith(("/metrics", "/v1/requests"))]
        self.assertEqual(len(probes), 6)
        self.assertTrue(all(call[1] == PREVIOUS for call in probes))
        restart = next(i for i, call in enumerate(self.calls) if call[:3] == ["launchctl", TARGET, "kickstart"])
        self.assertLess(max(i for i, call in enumerate(self.calls) if call in probes), restart)
        self.assertEqual(self.running, TARGET[:12])

    def test_permanently_busy(self):
        for state in ("queued", "running", "waiting_for_permission", "cancelling"):
            with self.subTest(state=state):
                result = self.assert_idle_skip({"default": {"requests": self.requests(state)}})
                self.assertIn('executing=0 nonterminal=1 sessions=["session-a"]', result.stderr)
        result = self.assert_idle_skip({"default": {"metrics": "ocean_turns_in_flight 2"}})
        self.assertIn("executing=2 nonterminal=0", result.stderr)

    def test_unavailable_or_invalid_activity(self):
        for endpoint, payloads in (
            ("metrics", (None, "", "ocean_turns_in_flight NaN", "ocean_turns_in_flight -1", "ocean_turns_in_flight 1e-999",
                         "ocean_turns_in_flight 0 extra", "ocean_turns_in_flight 0\nocean_turns_in_flight 0")),
            ("requests", (None, "{", "[]", '{"ok":true}', '{"ok":false,"requests":[]}',
                          '{"ok":true,"requests":[null]}', self.requests("unknown"), '{"ok":true,"requests":[{"state":"completed"}]}')),
        ):
            for payload in payloads:
                with self.subTest(endpoint=endpoint, payload=payload):
                    result = self.assert_idle_skip({"default": {endpoint: payload}})
                    self.assertIn("Activity observation unavailable", result.stderr)

    def test_non_success_http_status_blocks_even_valid_payload(self):
        for endpoint in ("metrics", "requests"):
            with self.subTest(endpoint=endpoint):
                self.assert_idle_skip({"default": {endpoint + "_status": 302}})

    def test_slow_observations_share_wait_budget(self):
        result = self.assert_idle_skip({"default": {"metrics_delay": 0.6, "requests_delay": 5}})
        self.assertIn("Activity observation unavailable", result.stderr)
        limits = [float(call[call.index("-m") + 1]) for call in self.calls
                  if call[-1].endswith(("/metrics", "/v1/requests"))]
        self.assertEqual(len(limits), 2)
        self.assertLessEqual(limits[0], 1)
        self.assertLess(limits[1], 0.4)
        self.assertLess(self.elapsed, 4)

    def test_lock_held_recheck_blocks_changed_activity(self):
        for observation in ({"metrics": "ocean_turns_in_flight 1"},
                            {"requests": self.requests("running")},
                            {"metrics": None}, {"requests": None}):
            with self.subTest(observation=observation):
                self.assert_idle_skip({"locked": observation}, "busy-at-promotion", idle_wait=5)

    def assert_rollback(self, promotion, recovery, reason, verified):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion, recovery)
        self.assertEqual(result.returncode, 70, result.stderr)
        self.assertEqual(self.status["result"], "error")
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertEqual(self.status["installed_sha"], PREVIOUS)
        self.assertTrue(self.rejected)
        restarts = [call[1] for call in self.calls
                    if call[0] == "launchctl" and call[2] == "kickstart"]
        self.assertEqual(restarts, [TARGET, PREVIOUS], result.stderr)
        recovery_probes = [
            call[-1] for call in self.calls if call[:2] == ["curl", PREVIOUS]
        ]
        self.assertIn("http://127.0.0.1:4780/health", recovery_probes)
        if verified:
            self.assertEqual(self.status["reason"], reason)
            self.assertIn("http://127.0.0.1:4780/ready", recovery_probes)
            self.assertIn("restored " + PREVIOUS[:12], result.stderr)
        else:
            self.assertEqual(self.status["reason"], reason + " rollback-recovery-unproven")
            self.assertIn("rollback could not prove recovery", result.stderr)
            self.assertNotIn("restored " + PREVIOUS[:12], result.stderr)

    def test_failed_promotion_verifies_previous_health_and_readiness(self):
        for promotion, reason in (("kickstart", "kickstart-failed"), ("ready", "health-check-failed")):
            with self.subTest(promotion=promotion):
                self.assert_rollback(promotion, "success", reason, verified=True)

    def test_failed_rollback_is_reported_for_both_promotion_failures(self):
        for promotion, recovery, reason in (
            ("ready", "kickstart", "health-check-failed"),
            ("kickstart", "kickstart-serving", "kickstart-failed"),
            ("kickstart", "stale-health", "kickstart-failed"),
            ("kickstart", "ready", "kickstart-failed"),
            ("kickstart", "stale-ready", "kickstart-failed"),
        ):
            with self.subTest(promotion=promotion, recovery=recovery):
                self.assert_rollback(promotion, recovery, reason, verified=False)


if __name__ == "__main__":
    unittest.main()
