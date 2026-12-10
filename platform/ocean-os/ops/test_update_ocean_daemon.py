#!/usr/bin/env python3
"""Exercise the updater with fixture-only build, network, and service commands."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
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
    loaded = home / "loaded"
    unloading = home / "unloading"
    if args[0] == "print-disabled":
        print('disabled services = {\n "dev.risingtides.ocean-daemon" => ' + ('true' if fixture.get("disabled") else 'false') + '\n}')
    elif args[0] == "print":
        if unloading.exists():
            count = int(unloading.read_text()) - 1
            unloading.write_text(str(count))
            if count <= 0:
                loaded.unlink(missing_ok=True)
                unloading.unlink()
        sys.exit(0 if loaded.exists() else 113)
    elif args[0] == "bootout":
        if loaded.exists():
            unloading.write_text("3" if fixture.get("async_unload") else "1")
        running.write_text("")
    elif args[0] == "bootstrap":
        if loaded.exists():
            (home / "bootstrap-before-unload").touch()
            sys.exit(98)  # tests must prove absence before every bootstrap
        mode = fixture["promotion"] if selected.startswith("1") else fixture["recovery"]
        attempts = home / ("attempts-" + selected)
        count = int(attempts.read_text()) + 1 if attempts.exists() else 1
        attempts.write_text(str(count))
        if mode == "bootstrap" or (mode == "transient" and count == 1):
            sys.exit(23)
        loaded.touch()
        running.write_text(selected[:12])
        if mode == "bootstrap-serving":
            sys.exit(23)
    else:
        sys.exit(98)
elif name == "curl":
    url = args[-1]
    if url.startswith("https://api.github.com/") and url.endswith(
        "/commits/" + "1" * 40 + "/check-runs?per_page=100"
    ):
        print(json.dumps({"check_runs": fixture["checks"]}))
    elif url.endswith("/metrics"):
        observations = home / "observations"
        count = int(observations.read_text()) if observations.exists() else 0
        activity = fixture.get("activity", ["idle"])
        state = activity[min(count, len(activity) - 1)]
        if state == "slow":
            import time
            time.sleep(int(args[args.index("-m") + 1]))
            sys.exit(28)
        if state == "unavailable":
            sys.exit(22)
        print("ocean_turns_in_flight " + ("1" if state == "turn" else "0"))
    elif url.endswith("/v1/requests"):
        observations = home / "observations"
        count = int(observations.read_text()) if observations.exists() else 0
        activity = fixture.get("activity", ["idle"])
        state = activity[min(count, len(activity) - 1)]
        observations.write_text(str(count + 1))
        if state == "invalid":
            print('{"ok": true, "requests": [null]}')
        else:
            print(json.dumps({"ok": True, "requests": [{"state": "running" if state == "busy" else "completed", "session_id": "session-active"}]}))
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
    def run_update(self, checks, promotion="success", recovery="success", activity=None, async_unload=False, disabled=False):
        with tempfile.TemporaryDirectory(prefix="ocean-daemon-update-") as tmp:
            home = Path(tmp)
            script = home / SOURCE.name
            script.write_text(re.sub(
                r"(?<=\$)HOME\b|(?<=\$\{)HOME\b", "OCEAN_UPDATE_FIXTURE_HOME", SOURCE.read_text().replace("remaining <= 15", "remaining <= 1").replace("remaining=15", "remaining=1")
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
            (home / "loaded").touch()
            (home / "fixture.json").write_text(json.dumps({
                "checks": checks, "promotion": promotion, "recovery": recovery,
                "activity": activity or ["idle"], "async_unload": async_unload, "disabled": disabled,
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
            env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = "3"
            completed = subprocess.run(
                ["/bin/bash", str(script)], env=env, capture_output=True, text=True, timeout=20
            )
            self.calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
            self.status = json.loads((libexec / "update/state.json").read_text())
            self.selected = current.resolve().name
            self.rejected = (libexec / "update/rejected" / TARGET).exists()
            self.assertFalse(any(call[0] == "launchctl" and call[2] == "kickstart" for call in self.calls))
            self.assertTrue(previous_bin.exists())
            self.assertFalse((home / "bootstrap-before-unload").exists())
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

    def assert_serial_restart(self, expected_bootstraps=1):
        unloading = False
        absent_observed = False
        bootstraps = 0
        for call in self.calls:
            if call[0] != "launchctl":
                continue
            action = call[2]
            self.assertNotEqual(action, "kickstart")
            if action == "bootout":
                unloading = True
                absent_observed = False
            elif action == "print" and unloading:
                absent_observed = True
            elif action == "bootstrap":
                self.assertTrue(absent_observed, self.calls)
                bootstraps += 1
                unloading = False
        self.assertEqual(bootstraps, expected_bootstraps)

    def test_disabled_loaded_job_is_not_restarted(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], disabled=True)
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertEqual(self.status["reason"], "job-disabled-or-unknown")
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertFalse(any(call[0] == "launchctl" and call[2] in ("bootout", "bootstrap", "enable", "disable") for call in self.calls))

    def test_busy_request_becomes_terminal_before_restart(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity=["busy", "idle"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('sessions=["session-active"]', result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assert_serial_restart()

    def test_timeout_and_invalid_observations_never_restart(self):
        for state in ("busy", "turn", "unavailable", "invalid", "slow"):
            with self.subTest(state=state):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity=[state])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], "busy-after-wait")
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertFalse(self.rejected)
                self.assertFalse(any(call[0] == "launchctl" and call[2] in ("bootout", "bootstrap") for call in self.calls))

    def test_activity_is_rechecked_under_lock(self):
        for state in ("busy", "unavailable", "invalid"):
            result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity=["idle", state])
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.status["reason"], "activity-recheck-failed")
            self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
            self.assertFalse(any(call[0] == "launchctl" and call[2] in ("bootout", "bootstrap") for call in self.calls))

    def test_async_unload_and_transient_bootstrap(self):
        for mode, attempts in (("success", 1), ("transient", 2)):
            result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion=mode, async_unload=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.status["result"], "installed")
            self.assert_serial_restart(attempts)

    def assert_rollback(self, promotion, recovery, reason, verified):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion, recovery)
        self.assertEqual(result.returncode, 70, result.stderr)
        self.assertEqual(self.status["result"], "error")
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertEqual(self.status["installed_sha"], PREVIOUS)
        self.assertTrue(self.rejected)
        if verified:
            self.assert_serial_restart(4 if promotion == "bootstrap" else 2)
        restarts = [call[1] for call in self.calls
                    if call[0] == "launchctl" and call[2] == "bootstrap"]
        self.assertEqual(list(dict.fromkeys(restarts)), [TARGET, PREVIOUS], result.stderr)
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
        for promotion, reason in (("bootstrap", "restart-failed"), ("ready", "health-check-failed")):
            with self.subTest(promotion=promotion):
                self.assert_rollback(promotion, "success", reason, verified=True)

    def test_failed_rollback_is_reported_for_both_promotion_failures(self):
        for promotion, recovery, reason in (
            ("ready", "bootstrap", "health-check-failed"),
            ("bootstrap", "bootstrap-serving", "restart-failed"),
            ("bootstrap", "stale-health", "restart-failed"),
            ("bootstrap", "ready", "restart-failed"),
            ("bootstrap", "stale-ready", "restart-failed"),
        ):
            with self.subTest(promotion=promotion, recovery=recovery):
                self.assert_rollback(promotion, recovery, reason, verified=False)


if __name__ == "__main__":
    unittest.main()
