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
        print('disabled services = {\n "dev.risingtides.ocean-daemon" => ' +
              ('true' if fixture.get("disabled") else 'false') + '\n}')
    elif args[0] == "print":
        if unloading.exists():
            count = int(unloading.read_text())
            if count:
                unloading.write_text(str(count - 1))
            else:
                loaded.unlink(missing_ok=True)
                unloading.unlink()
        sys.exit(0 if loaded.exists() else 113)
    elif args[0] == "bootout":
        unloading.write_text(str(fixture.get("unload_polls", 0)))
        running.write_text("")
    elif args[0] == "bootstrap":
        if loaded.exists() or unloading.exists():
            (home / "bootstrap-before-unload").touch()
            sys.exit(98)
        mode = fixture["promotion"] if selected.startswith("1") else fixture["recovery"]
        attempts = home / ("attempts-" + selected)
        count = int(attempts.read_text()) if attempts.exists() else 0
        attempts.write_text(str(count + 1))
        if mode == "bootstrap" or (mode == "transient" and count == 0):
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
        polls = home / "polls"
        count = int(polls.read_text()) if polls.exists() else 0
        polls.write_text(str(count + 1))
        if count > 0 and fixture.get("activity") not in ("busy", "turn", "unavailable", "invalid", "finishes", "requests-unavailable", "invalid-requests", "slow-requests"):
            if not (libexec / ".install-lock").exists():
                sys.exit(99)
        activity = fixture.get("activity")
        if activity == "unavailable" or (activity == "recheck-unavailable" and count > 0):
            sys.exit(22)
        print("ocean_turns_in_flight " + ("nan" if activity == "invalid" else
              "1" if activity == "turn" else "0"))
    elif url.endswith("/v1/requests"):
        activity = fixture.get("activity")
        if activity == "requests-unavailable":
            sys.exit(22)
        if activity == "invalid-requests":
            print('{"ok": true, "requests": [null]}')
            sys.exit(0)
        if activity == "slow-requests":
            import time
            time.sleep(float(args[args.index("-m") + 1]))
            sys.exit(22)
        count = int((home / "polls").read_text())
        busy = activity == "busy" or (activity == "finishes" and count == 1) or (activity == "recheck" and count > 1)
        requests = [{"state": "running" if busy else "completed", "session_id": "session-123"}]
        print(json.dumps({"ok": True, "requests": requests}))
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
    def run_update(self, checks, promotion="success", recovery="success", **options):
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
            (home / "loaded").touch()
            plist = home / "Library/LaunchAgents/dev.risingtides.ocean-daemon.plist"
            plist.parent.mkdir(parents=True)
            plist.touch()
            (home / "fixture.json").write_text(json.dumps({
                "checks": checks, "promotion": promotion, "recovery": recovery, **options,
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
            env["OCEAN_DAEMON_UNLOAD_TIMEOUT"] = "5"
            env["OCEAN_DAEMON_BOOTSTRAP_TIMEOUT"] = "2"
            completed = subprocess.run(
                ["/bin/bash", str(script)], env=env, capture_output=True, text=True, timeout=20
            )
            self.calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
            self.status = json.loads((libexec / "update/state.json").read_text())
            self.selected = current.resolve().name
            self.rejected = (libexec / "update/rejected" / TARGET).exists()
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
        self.assertEqual(sum(c[0] == "launchctl" and c[2] == "bootstrap" for c in self.calls), 1)
        self.assert_serialized()

    def assert_serialized(self):
        last_print = None
        for call in self.calls:
            if call[0] != "launchctl":
                continue
            self.assertNotIn("kickstart", call)
            if call[2] == "print":
                last_print = call
            if call[2] == "bootstrap":
                self.assertIsNotNone(last_print)
                # The mock rejects bootstrap while loaded or asynchronously unloading.
                last_print = None

    def test_busy_request_finishes_before_restart(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity="finishes", unload_polls=2)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("nonterminal=1 sessions=session-123", result.stderr)
        self.assertEqual(sum(c[0] == "launchctl" and c[2] == "bootstrap" for c in self.calls), 1)
        self.assert_serialized()

    def test_busy_or_unavailable_times_out_without_restart(self):
        for activity in ("busy", "turn", "unavailable", "invalid", "recheck", "recheck-unavailable", "requests-unavailable", "invalid-requests", "slow-requests"):
            with self.subTest(activity=activity):
                start = time.monotonic()
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], activity=activity)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertLess(time.monotonic() - start, 7)
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertFalse(self.rejected)
                self.assertFalse(any(c[0] == "launchctl" and c[2] in ("bootout", "bootstrap", "kickstart") for c in self.calls))

    def test_disabled_label_is_not_restarted(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], disabled=True)
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertFalse(any(c[0] == "launchctl" and c[2] in ("bootout", "bootstrap", "enable", "disable") for c in self.calls))

    def test_transient_bootstrap_failure_retries_after_unload(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion="transient", unload_polls=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sum(c[0] == "launchctl" and c[2] == "bootstrap" for c in self.calls), 2)
        self.assert_serialized()

    def assert_rollback(self, promotion, recovery, reason, verified):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion, recovery)
        self.assertEqual(result.returncode, 70, result.stderr)
        self.assertEqual(self.status["result"], "error")
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertEqual(self.status["installed_sha"], PREVIOUS)
        self.assertTrue(self.rejected)
        restarts = [call[1] for call in self.calls
                    if call[0] == "launchctl" and call[2] == "bootstrap"]
        self.assertEqual(list(dict.fromkeys(restarts)), [TARGET, PREVIOUS], result.stderr)
        self.assert_serialized()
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
        for promotion, reason in (("bootstrap", "bootstrap-failed"), ("ready", "health-check-failed")):
            with self.subTest(promotion=promotion):
                self.assert_rollback(promotion, "success", reason, verified=True)

    def test_failed_rollback_is_reported_for_both_promotion_failures(self):
        for promotion, recovery, reason in (
            ("ready", "bootstrap", "health-check-failed"),
            ("bootstrap", "bootstrap-serving", "bootstrap-failed"),
            ("bootstrap", "stale-health", "bootstrap-failed"),
            ("bootstrap", "ready", "bootstrap-failed"),
            ("bootstrap", "stale-ready", "bootstrap-failed"),
        ):
            with self.subTest(promotion=promotion, recovery=recovery):
                self.assert_rollback(promotion, recovery, reason, verified=False)


if __name__ == "__main__":
    unittest.main()
