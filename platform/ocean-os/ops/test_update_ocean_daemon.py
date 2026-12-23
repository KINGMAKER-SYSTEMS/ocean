#!/usr/bin/env python3
"""Exercise the updater with fixture-only build, network, and service commands."""

from contextlib import contextmanager
import configparser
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
HELPER = SOURCE.parent.parent / "packaging/npm/ocean-daemon-update-common.sh"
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
    if args[2] == "rev-parse" and args[-1] in ("origin/main", "refs/remotes/origin/main"):
        print((home / "origin-main").read_text())
    elif args[2] == "rev-parse" and args[-1] == "HEAD":
        print("1" * 40)
    elif args[2] not in ("rev-parse", "fetch", "checkout", "status"):
        sys.exit(98)
elif name == "cargo":
    dest = Path(args[args.index("--target-dir") + 1]) / "release/ocean-daemon"
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text("#!/bin/sh\nprintf '%s\\n' 111111111111\n")
    dest.chmod(0o755)
elif name == "uname":
    print(fixture["kernel"])
elif name == "systemctl":
    unit = args[-1]
    if args[:4] == ["--user", "show", "-p", "LoadState"]:
        print("loaded" if unit in fixture["units"] else "not-found")
    elif args[:4] == ["--user", "show", "-p", "UnitFileState"]:
        print(fixture["unit_state"])
    elif args[:4] == ["--user", "show", "-p", "ActiveState"]:
        print((home / "job").read_text())
    elif args[:4] == ["--user", "show", "-p", "ExecStart"]:
        path = str(libexec / "current") if fixture["managed"] else "/ad-hoc/ocean-daemon"
        print("{ path=" + path + " ; argv[]=" + path + " ; }")
    elif args[1] in ("stop", "reset-failed", "restart"):
        if not (libexec / ".install-lock").is_dir() or unit not in fixture["units"]:
            (home / "violation").write_text("systemd operation without lock or wrong unit")
            sys.exit(98)
        if args[1] == "stop":
            if fixture["unload"] != "absent":
                sys.exit(1)
            (home / "job").write_text("inactive")
            running.write_text("")
        elif args[1] == "reset-failed":
            (home / "start-limited").unlink(missing_ok=True)
        else:
            if (home / "start-limited").exists():
                sys.exit(1)
            if (home / "job").read_text() != "inactive":
                (home / "violation").write_text("restart without proven stop")
                sys.exit(98)
            mode = fixture["promotion"] if selected.startswith("1") else fixture["recovery"]
            if mode == "bootstrap":
                sys.exit(1)
            (home / "job").write_text("active")
            running.write_text(selected[:12])
    elif args[1] not in ("daemon-reload", "enable"):
        sys.exit(98)
elif name == "launchctl":
    label = "dev.risingtides.ocean-daemon"
    domain = f"gui/{os.getuid()}"
    job = home / "job"
    state = job.read_text()

    def require(condition):
        if not condition:
            (home / "violation").write_text(str(args))
            sys.exit(98)

    require((libexec / ".install-lock").is_dir())
    if args[0] == "print-disabled":
        require(args == ["print-disabled", domain])
        override = fixture["override"]
        if override == "error":
            sys.exit(17)
        print('disabled services = {')
        if override != "absent":
            print(f'    "{label}" => {override}')
        print('}')
    elif args[0] == "bootout":
        require(args == ["bootout", f"{domain}/{label}"])
        if state in ("absent", "proven-absent"):
            sys.exit(113)
        state = fixture["unload"]
        job.write_text(state)
        if state == "absent":
            running.write_text("")
        if state == "unloading":
            sys.exit(23)
    elif args[0] == "print":
        require(args == ["print", f"{domain}/{label}"])
        if state == "unknown":
            sys.exit(5)
        if state in ("absent", "proven-absent"):
            job.write_text("proven-absent")
            sys.exit(113)
        if state == "unloading":
            # Still loaded on the first observation; only the next print proves absence.
            job.write_text("absent")
            running.write_text("")
    elif args[0] == "bootstrap":
        require(args == ["bootstrap", domain,
                         str(home / "Library/LaunchAgents" / (label + ".plist"))])
        require(state == "proven-absent" and not running.read_text())
        attempt = home / ("attempts-" + selected)
        count = int(attempt.read_text()) + 1 if attempt.exists() else 1
        attempt.write_text(str(count))
        mode = fixture["promotion"] if selected.startswith("1") else fixture["recovery"]
        job.write_text("absent")  # invalidate the previous absence proof
        if mode == "bootstrap" or (mode == "transient" and count == 1):
            sys.exit(23)
        if mode == "bootstrap-unknown":
            job.write_text("unknown")
            sys.exit(23)
        job.write_text("loaded")
        running.write_text(selected[:12])
        if mode == "bootstrap-serving":
            sys.exit(23)
    else:
        require(False)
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
        busy = os.environ.get("FIXTURE_BUSY_FILE")
        if endpoint == "metrics" and busy and Path(busy).exists():
            observation = {"metrics": "ocean_turns_in_flight 1"}
        if endpoint == "requests" and phase == "locked" and fixture["supersede_at_promotion"]:
            (home / "origin-main").write_text("3" * 40)
        delay = observation.get(endpoint + "_delay", 0)
        limit = float(args[args.index("-m") + 1])
        time.sleep(min(delay, limit))
        if delay >= limit:
            sys.exit(28)
        if observation.get(endpoint + "_transport"):
            sys.exit(observation[endpoint + "_transport"])
        if not running.read_text():
            sys.exit(7)
        value = observation.get(endpoint, "ocean_turns_in_flight 0" if endpoint == "metrics"
                                else json.dumps({"ok": True, "requests": []}))
        if value is None:
            sys.exit(22)
        print(value, end="\n" + str(observation.get(endpoint + "_status", 200)))
    elif url.endswith(("/health", "/ready")):
        if not (libexec / ".install-lock").is_dir() and not fixture.get("allow_prelock_health") and "-w" not in args:
            (home / "violation").write_text("health probe without installer lock")
            sys.exit(98)
        rev = running.read_text()
        if not rev:
            sys.exit(7)
        mode = fixture["promotion"] if rev.startswith("1") else fixture["recovery"]
        endpoint = url.rsplit("/", 1)[-1]
        if mode == "stale-" + endpoint:
            rev = "3" * 12
        body = {"ok": mode != endpoint, "rev": rev}
        guard = fixture["guard"]
        if endpoint == "health" and guard:
            # One state per answer; the last one stays.
            seen = home / "guard-answers"
            count = int(seen.read_text()) if seen.exists() else 0
            seen.write_text(str(count + 1))
            body["delete_guard"] = {"state": guard[min(count, len(guard) - 1)]}
        print(json.dumps(body), end="\n200\n" if "-w" in args else "\n")
    else:
        sys.exit(98)
else:
    sys.exit(98)
"""


class UpdaterFixture(unittest.TestCase):
    @contextmanager
    def updater(self, checks, promotion="success", recovery="success",
                activity=None, idle_wait=5, unload="absent", override="false",
                supersede_at_promotion=False, repo_mode=False, kernel="Darwin",
                unit="ocean-rs.service", unit_state="enabled", dead=False,
                on_main=False, managed=True, job_state=None, running_rev=None, guard=None):
        with tempfile.TemporaryDirectory(prefix="ocean-daemon-update-") as tmp:
            home = Path(tmp)
            libexec = home / ".local/libexec/ocean-daemon"
            component = home / "checkout/platform/ocean-os"
            script_dir = component / "ops" if repo_mode else libexec / "update"
            helper_dir = component / "packaging/npm" if repo_mode else script_dir
            script_dir.mkdir(parents=True)
            helper_dir.mkdir(parents=True, exist_ok=True)
            (helper_dir / HELPER.name).write_bytes(HELPER.read_bytes())
            script = script_dir / SOURCE.name
            script.write_text(re.sub(
                r"(?<=\$)HOME\b|(?<=\$\{)HOME\b", "OCEAN_UPDATE_FIXTURE_HOME", SOURCE.read_text()
            ))
            repo = home / "dev/ocean"
            (repo / ".git").mkdir(parents=True)
            (repo / "platform/ocean-os").mkdir(parents=True)
            libexec.mkdir(parents=True, exist_ok=True)
            previous_bin = libexec / f"ocean-daemon-{PREVIOUS}"
            previous_bin.touch(mode=0o755)
            current = libexec / "current"
            current.symlink_to(previous_bin.name)
            (home / "running").write_text("" if dead else running_rev or PREVIOUS[:12])
            (home / "job").write_text(job_state or ("failed" if dead else "loaded"))
            if dead:
                (home / "start-limited").touch()
            (home / "origin-main").write_text(PREVIOUS if on_main else TARGET)
            plist = home / "Library/LaunchAgents/dev.risingtides.ocean-daemon.plist"
            plist.parent.mkdir(parents=True)
            plist.touch()
            (home / "fixture.json").write_text(json.dumps({
                "kernel": kernel, "units": unit.split(), "unit_state": unit_state,
                "managed": managed, "allow_prelock_health": on_main or dead,
                "checks": checks, "promotion": promotion, "recovery": recovery,
                "activity": activity or {},
                "unload": unload, "override": override, "guard": guard,
                "supersede_at_promotion": supersede_at_promotion,
            }))
            mocks = home / ".cargo/bin"
            mocks.mkdir(parents=True)
            for name in ("git", "cargo", "launchctl", "curl", "uname", "systemctl"):
                path = mocks / name
                path.write_text(f"#!{sys.executable}\n" + MOCK)
                path.chmod(0o755)
            timeout = mocks / "timeout"
            timeout.write_text('#!/bin/sh\nshift\nexec "$@"\n')
            timeout.chmod(0o755)

            env = {key: value for key, value in os.environ.items()
                   if not key.startswith("OCEAN_UPDATE_") and key != "GITHUB_TOKEN"}
            env["OCEAN_UPDATE_FIXTURE_HOME"] = str(home)
            env["XDG_CONFIG_HOME"] = str(home / ".config")
            env["OCEAN_UPDATE_HEALTH_TIMEOUT"] = "2"
            env["OCEAN_UPDATE_GUARD_TIMEOUT"] = "4"
            env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = str(idle_wait)
            env["OCEAN_UPDATE_UNLOAD_TIMEOUT"] = "3"
            env["OCEAN_UPDATE_BOOTSTRAP_TIMEOUT"] = "3"
            yield home, libexec, ["/bin/bash", str(script)], env

    def run_update(self, *args, **kwargs):
        with self.updater(*args, **kwargs) as (home, libexec, command, env):
            started = time.monotonic()
            completed = subprocess.run(
                command, env=env, capture_output=True, text=True, timeout=30
            )
            self.elapsed = time.monotonic() - started
            self.running = (home / "running").read_text()
            self.calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
            self.status = json.loads((libexec / "update/state.json").read_text())
            self.selected = (libexec / "current").resolve().name
            self.rejected = (libexec / "update/rejected" / TARGET).exists()
            self.assertFalse((home / "violation").exists(), completed.stderr)
            for action in ("kickstart", "enable", "disable"):
                self.assertFalse(self.launch_calls(action))
            self.assertTrue((libexec / f"ocean-daemon-{PREVIOUS}").exists())
            self.assertFalse((libexec / ".install-lock").exists())
            self.assertFalse((libexec / "update/.lock").exists())
            return completed

    def test_missing_deployed_helper_fails_before_running_update(self):
        with self.updater([BUILD_OCEAN, BUILD_SURFACE]) as (home, libexec, command, env):
            (libexec / "update" / HELPER.name).unlink()
            result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 69, result.stderr)
            self.assertIn("daemon updater helper missing or unreadable", result.stderr)
            self.assertFalse((home / "calls").exists())
            self.assertFalse((libexec / "update/state.json").exists())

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

    def launch_calls(self, action):
        return [call for call in self.calls if call[:1] == ["launchctl"] and call[2] == action]

    def test_successful_and_skipped_required_checks_allow_promotion(self):
        for unload, override in (("absent", "absent"), ("unloading", "false")):
            with self.subTest(unload=unload):
                result = self.run_update([BUILD_SCOPE, BUILD_OCEAN, BUILD_SURFACE],
                                         unload=unload, override=override, repo_mode=unload == "unloading")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["result"], "installed")
                self.assertEqual(self.selected, f"ocean-daemon-{TARGET}")
                self.assertEqual(len(self.launch_calls("bootstrap")), 1)
                self.assertEqual([call[1] for call in self.launch_calls("bootout")], [PREVIOUS])

    def test_new_version_needs_a_working_delete_guard(self):
        for guard in (["broken"], ["starting", "starting", "broken"], ["starting"]):
            with self.subTest(guard=guard):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], guard=guard)
                self.assertEqual(result.returncode, 70, result.stderr)
                self.assertEqual(self.status["reason"], "delete-guard-not-working")
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertEqual(self.running, PREVIOUS[:12])
                self.assertTrue(self.rejected)

    def test_other_delete_guard_states_allow_promotion(self):
        # An older version sends no state, which every other test covers.
        for guard in (["starting", "starting", "active"], ["off"], ["unsupported"]):
            with self.subTest(guard=guard):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], guard=guard)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["result"], "installed")
                self.assertEqual(self.running, TARGET[:12])

    def test_broken_delete_guard_on_the_current_version_does_not_restart(self):
        result = self.run_update([], on_main=True, guard=["broken"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], "main-equals-installed")
        self.assertFalse(self.launch_calls("bootout"))

    def test_transient_bootstrap_failure_is_retried(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion="transient", override="enabled")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assertEqual(len(self.launch_calls("bootstrap")), 2)
        self.assertEqual(len(self.launch_calls("bootout")), 1)

    def test_unknown_or_stuck_unload_never_bootstraps(self):
        for unload in ("unknown", "loaded"):
            with self.subTest(unload=unload):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], unload=unload)
                self.assertEqual(result.returncode, 70, result.stderr)
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertTrue(self.rejected)
                self.assertIn("rollback-recovery-unproven", self.status["reason"])
                self.assertFalse(self.launch_calls("bootstrap"))

    def test_disabled_or_unknown_override_prevents_restart(self):
        for override in ("true", "disabled", "trueXYZ", "error"):
            with self.subTest(override=override):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], override=override)
                self.assertEqual(result.returncode, 75, result.stderr)
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertEqual(self.status["reason"], "label-disabled-or-unknown")
                self.assertFalse(self.launch_calls("bootout"))
                self.assertFalse(self.launch_calls("bootstrap"))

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
        self.assertFalse(any(call[0] == "launchctl" and call[2] not in ("print", "print-disabled")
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
        restart = next(i for i, call in enumerate(self.calls) if call[:3] == ["launchctl", PREVIOUS, "bootout"])
        self.assertLess(max(i for i, call in enumerate(self.calls) if call in probes), restart)
        self.assertEqual(self.running, TARGET[:12])

    def test_overlapping_idle_waits(self):
        for superseded in (True, False):
            with self.subTest(superseded=superseded):
                with self.updater([BUILD_OCEAN, BUILD_SURFACE], idle_wait=30) as (
                    home, libexec, command, env
                ):
                    runs = []
                    try:
                        for name in ("a", "b"):
                            busy = home / f"busy-{name}"
                            busy.touch()
                            output = home / f"output-{name}"
                            with output.open("w") as log:
                                run = subprocess.Popen(
                                    command, env={**env, "FIXTURE_BUSY_FILE": str(busy)},
                                    stdout=log, stderr=subprocess.STDOUT,
                                )
                            runs.append(run)
                            deadline = time.monotonic() + 10
                            while "executing=1" not in output.read_text():
                                self.assertIsNone(run.poll(), output.read_text())
                                self.assertLess(time.monotonic(), deadline, output.read_text())
                                time.sleep(0.02)
                        self.assertFalse((libexec / "update/.lock").exists())
                        if superseded:
                            (home / "next-main").write_text("3" * 40)
                            (home / "next-main").replace(home / "origin-main")
                        for name, run in zip(("a", "b"), runs):
                            (home / f"busy-{name}").unlink()
                            self.assertEqual(run.wait(timeout=10), 0,
                                             (home / f"output-{name}").read_text())
                        calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
                        self.assertEqual(sum(call[0] == "cargo" for call in calls), 2)
                        self.assertEqual(sum(call[0] == "launchctl" and call[2] == "bootout"
                                             for call in calls), 0 if superseded else 1)
                        status = json.loads((libexec / "update/state.json").read_text())
                        self.assertEqual(status["result"], "skip")
                        self.assertEqual(status["reason"], "target-superseded" if superseded
                                         else "selection-changed-during-run")
                        if superseded:
                            self.assertIn("target-superseded", (home / "output-a").read_text())
                            self.assertEqual((home / "running").read_text(), PREVIOUS[:12])
                    finally:
                        for run in runs:
                            if run.poll() is None:
                                run.kill()
                                run.wait()

    def test_main_moves_during_lock_held_idle_recheck(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], supersede_at_promotion=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "skip")
        self.assertEqual(self.status["reason"], "target-superseded")
        self.assertEqual(self.running, PREVIOUS[:12])
        self.assertFalse(self.launch_calls("bootout"))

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
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion, recovery,
                                 unload="unloading" if promotion == "ready" and verified else "absent")
        self.assertEqual(result.returncode, 70, result.stderr)
        self.assertEqual(self.status["result"], "error")
        self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
        self.assertEqual(self.status["installed_sha"], PREVIOUS)
        self.assertTrue(self.rejected)
        self.assertEqual([call[1] for call in self.launch_calls("bootout")], [PREVIOUS, TARGET])
        restarts = [call[1] for call in self.launch_calls("bootstrap")]
        self.assertIn(TARGET, restarts)
        self.assertIn(PREVIOUS, restarts)
        self.assertEqual(restarts, sorted(restarts), result.stderr)
        for rev, mode in ((TARGET, promotion), (PREVIOUS, recovery)):
            attempts = restarts.count(rev)
            if mode == "bootstrap":
                self.assertIn("bootstrap retry deadline", result.stderr)
                self.assertGreaterEqual(attempts, 1)
                self.assertLessEqual(attempts, 3)
            else:
                self.assertEqual(attempts, 1, result.stderr)
        recovery_probes = [
            call[-1] for call in self.calls if call[:2] == ["curl", PREVIOUS]
        ]
        self.assertIn("http://127.0.0.1:4780/health", recovery_probes)
        if verified or recovery in ("bootstrap-serving", "ready", "stale-ready"):
            self.assertIn("http://127.0.0.1:4780/ready", recovery_probes)
        if verified:
            self.assertEqual(self.status["reason"], reason)
            self.assertIn("restored " + PREVIOUS[:12], result.stderr)
        else:
            self.assertEqual(self.status["reason"], reason + " rollback-recovery-unproven")
            self.assertIn("rollback could not prove recovery", result.stderr)
            self.assertNotIn("restored " + PREVIOUS[:12], result.stderr)

    def test_failed_promotion_verifies_previous_health_and_readiness(self):
        for promotion, reason in (("bootstrap", "restart-failed"),
                                  ("bootstrap-serving", "restart-failed"),
                                  ("bootstrap-unknown", "restart-failed"),
                                  ("ready", "health-check-failed")):
            with self.subTest(promotion=promotion):
                self.assert_rollback(promotion, "success", reason, verified=True)

    def test_failed_rollback_is_reported_for_both_promotion_failures(self):
        for promotion, recovery, reason in (
            ("ready", "bootstrap", "health-check-failed"),
            ("bootstrap-serving", "bootstrap-serving", "restart-failed"),
            ("bootstrap-serving", "stale-health", "restart-failed"),
            ("bootstrap-serving", "ready", "restart-failed"),
            ("bootstrap-serving", "stale-ready", "restart-failed"),
        ):
            with self.subTest(promotion=promotion, recovery=recovery):
                self.assert_rollback(promotion, recovery, reason, verified=False)


    def systemd_calls(self, action):
        return [call for call in self.calls if call[0] == "systemctl" and call[3] == action]

    def test_linux_units_promote_only_after_idle_and_stop(self):
        for unit in ("ocean-rs.service", "ocean-daemon.service"):
            with self.subTest(unit=unit):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux", unit=unit)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.running, TARGET[:12])
                self.assertEqual(self.status["result"], "installed")
                self.assertIsNotNone(self.status["updated_at"])
                self.assertEqual([call[1] for call in self.systemd_calls("stop")], [PREVIOUS])
                self.assertEqual([call[1] for call in self.systemd_calls("restart")], [TARGET])
                self.assertFalse(any(call[0] == "launchctl" for call in self.calls))
                self.assertTrue(all(call[-1] == unit for call in self.systemd_calls("restart")))

    def test_linux_busy_or_malformed_activity_defers(self):
        for observation in ({"metrics": "ocean_turns_in_flight 1"},
                            {"requests": self.requests("running")},
                            {"metrics": None}, {"requests": "not-json"}):
            with self.subTest(observation=observation):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux",
                                         idle_wait=1, activity={"default": observation})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], "busy-after-wait")
                self.assertFalse(self.systemd_calls("stop"))

    def test_unreachable_activity_with_responsive_health_does_not_recover(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux", idle_wait=1,
                                 activity={"default": {"metrics_transport": 7, "requests_transport": 7}})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], "busy-after-wait")
        self.assertFalse(self.systemd_calls("stop"))

    def test_linux_lock_held_recheck_blocks_new_activity(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux",
                                 activity={"locked": {"requests": self.requests("running")}})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], "busy-at-promotion")
        self.assertFalse(self.systemd_calls("stop"))

    def test_linux_failed_revision_or_restart_rolls_back(self):
        for mode in ("stale-health", "stale-ready", "ready", "bootstrap"):
            with self.subTest(mode=mode):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux", promotion=mode)
                self.assertEqual(result.returncode, 70, result.stderr)
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertEqual(self.running, PREVIOUS[:12])
                self.assertTrue(self.rejected)
                self.assertNotIn("unproven", self.status["reason"])
                self.assertEqual([call[1] for call in self.systemd_calls("restart")], [TARGET, PREVIOUS])

    def test_linux_failed_rollback_and_stop_are_reported(self):
        for options in ({"promotion": "ready", "recovery": "stale-health"}, {"unload": "loaded"}):
            with self.subTest(options=options):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux", **options)
                self.assertEqual(result.returncode, 70, result.stderr)
                self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                self.assertIn("rollback-recovery-unproven", self.status["reason"])

    def test_linux_disabled_masked_unknown_or_ambiguous_units_are_not_restarted(self):
        for options in ({"unit_state": "disabled"}, {"unit_state": "masked"},
                        {"unit_state": "unknown"}, {"unit": ""},
                        {"unit": "ocean-rs.service ocean-daemon.service"}):
            with self.subTest(options=options):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel="Linux", **options)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertFalse(self.systemd_calls("stop"))
                self.assertFalse(self.systemd_calls("restart"))

    def test_dead_daemon_recovers_on_both_supervisors_including_current_main(self):
        for kernel in ("Darwin", "Linux"):
            for on_main in (False, True):
                with self.subTest(kernel=kernel, on_main=on_main):
                    result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel=kernel,
                                             dead=True, on_main=on_main, idle_wait=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(self.status["result"], "recovered")
                    self.assertEqual(self.status["reason"], "unreachable-daemon-recovered")
                    self.assertEqual(self.running, (PREVIOUS if on_main else TARGET)[:12])
                    self.assertIsNotNone(self.status["updated_at"])
                    self.assertEqual(any(call[0] == "cargo" for call in self.calls), not on_main)

    def test_current_selection_with_stale_listener_recovers_when_idle(self):
        for kernel in ("Darwin", "Linux"):
            with self.subTest(kernel=kernel):
                result = self.run_update([], kernel=kernel, on_main=True, running_rev="3" * 12)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.running, PREVIOUS[:12])
                self.assertEqual(self.status["result"], "recovered")
                self.assertEqual(self.status["reason"], "unhealthy-daemon-recovered")
                self.assertFalse(any(call[0] == "cargo" for call in self.calls))

    def test_absent_launchd_job_is_recovered_only_when_daemon_is_unreachable(self):
        for dead in (True, False):
            with self.subTest(dead=dead):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], dead=dead, job_state="absent")
                self.assertEqual(result.returncode, 0 if dead else 70, result.stderr)
                self.assertEqual(bool(self.launch_calls("bootstrap")), dead)

    def test_current_healthy_check_preserves_last_update_time(self):
        with self.updater([], kernel="Linux", on_main=True) as (home, libexec, command, env):
            status = libexec / "update/state.json"
            status.write_text(json.dumps({"updated_at": "2026-12-01T12:00:00Z"}))
            result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            state = json.loads(status.read_text())
            self.assertEqual(state["result"], "current")
            self.assertEqual(state["updated_at"], "2026-12-01T12:00:00Z")
            self.assertEqual(state["installed_sha"], PREVIOUS)
            calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
            self.assertFalse(any(call[0] == "cargo" or call[0] == "systemctl" and call[3] in ("stop", "restart") for call in calls))

    def test_dead_daemon_failed_promotion_rolls_back(self):
        for kernel in ("Darwin", "Linux"):
            with self.subTest(kernel=kernel):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel=kernel,
                                         dead=True, promotion="stale-health")
                self.assertEqual(result.returncode, 70, result.stderr)
                self.assertEqual(self.running, PREVIOUS[:12])
                self.assertNotIn("unproven", self.status["reason"])

    def test_linux_timer_installer_copies_units_without_restarting_daemon(self):
        installer = SOURCE.with_name("install-ocean-daemon-update.sh")
        for managed in (True, False):
            with self.subTest(managed=managed), self.updater(
                [], kernel="Linux", repo_mode=True, managed=managed
            ) as (home, libexec, command, env):
                root = Path(command[-1]).parent.parent
                script = root / "ops" / installer.name
                script.write_text(re.sub(r"(?<=\$)HOME\b|(?<=\$\{)HOME\b",
                                         "OCEAN_UPDATE_FIXTURE_HOME", installer.read_text()))
                deploy = root / "deploy"
                deploy.mkdir()
                for name in ("ocean-daemon-update.service", "ocean-daemon-update.timer"):
                    (deploy / name).write_bytes((SOURCE.parent.parent / "deploy" / name).read_bytes())
                result = subprocess.run(["/bin/bash", str(script)], env={**env, "PATH":
                                        str(home / ".cargo/bin") + ":" + env["PATH"]},
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0 if managed else 64, result.stderr)
                calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
                self.assertFalse(any(call[0] == "systemctl" and call[3] in ("stop", "restart")
                                     for call in calls))
                if managed:
                    units = home / ".config/systemd/user"
                    self.assertTrue((units / "ocean-daemon-update.service").is_file())
                    timer = (units / "ocean-daemon-update.timer").read_text()
                    self.assertIn("OnUnitInactiveSec=20min", timer)
                    self.assertIn("RandomizedDelaySec=5min", timer)
                    self.assertEqual((libexec / "update" / HELPER.name).read_bytes(), HELPER.read_bytes())
                    self.assertIn(["systemctl", PREVIOUS, "--user", "enable", "--now",
                                   "ocean-daemon-update.timer"], calls)


class SystemdTemplates(unittest.TestCase):
    def test_unit_templates_have_valid_sections_directives_and_installed_paths(self):
        deploy = SOURCE.parent.parent / "deploy"
        expected = {
            "service": {"Unit": {"Description", "After", "ConditionPathExists"},
                        "Service": {"Type", "WorkingDirectory", "Environment", "ExecStart",
                                    "TimeoutStartSec", "UMask"}},
            "timer": {"Unit": {"Description"},
                      "Timer": {"OnBootSec", "OnUnitInactiveSec", "RandomizedDelaySec", "Unit"},
                      "Install": {"WantedBy"}},
        }
        units = {}
        for suffix, sections in expected.items():
            unit = configparser.ConfigParser(interpolation=None)
            unit.optionxform = str
            unit.read_string((deploy / f"ocean-daemon-update.{suffix}").read_text())
            self.assertEqual(set(unit.sections()), set(sections))
            for section, directives in sections.items():
                self.assertEqual(set(unit[section]), directives)
            units[suffix] = unit
        service = units["service"]["Service"]
        self.assertEqual(service["Type"], "oneshot")
        self.assertEqual(service["WorkingDirectory"], "%h")
        self.assertEqual(service["ExecStart"],
                         '"%h/.local/libexec/ocean-daemon/update/update-ocean-daemon.sh"')
        self.assertEqual(units["timer"]["Timer"]["Unit"], "ocean-daemon-update.service")
        self.assertEqual(units["timer"]["Install"]["WantedBy"], "timers.target")


class PortableTimeout(unittest.TestCase):
    """The updater must run where no GNU `timeout` is installed (stock macOS)."""

    def run_block(self, commands, *, tools):
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = Path(tmp)
            for tool in tools:
                found = subprocess.run(
                    ["/bin/bash", "-c", f"type -P {tool}"],
                    capture_output=True, text=True, check=True,
                ).stdout.strip()
                (bin_dir / tool).symlink_to(found)
            return subprocess.run(
                ["/bin/bash", "-c", 'source "$1" || exit $?\n' + commands, "_", str(HELPER)],
                env={"PATH": str(bin_dir)}, capture_output=True, text=True, timeout=30,
            )

    def test_perl_fallback_reports_expiry_as_gnu_does(self):
        result = self.run_block(
            "set -u\n"
            "timeout 1 sleep 5; echo \"expired=$?\"\n"
            "timeout 5 true; echo \"ok=$?\"\n"
            "timeout 5 false; echo \"failed=$?\"\n"
            "timeout 5 no-such-command; echo \"missing=$?\"\n",
            tools=("perl", "sleep", "true", "false"),
        )
        self.assertEqual(
            result.stdout.split(), ["expired=124", "ok=0", "failed=1", "missing=127"],
            result.stderr,
        )

    def test_fallback_timeout_runs_a_command_under_a_clean_environment(self):
        result = self.run_block(
            "timeout 5 env -i PATH=\"$PATH\" sh -c 'echo probe-ok'\n",
            tools=("perl", "env", "sh"),
        )
        self.assertEqual(result.stdout.strip(), "probe-ok", result.stderr)

    def test_no_updater_reaches_timeout_through_env(self):
        # `timeout` may be a shell function (the fallback above), which `env` cannot run: on a Mac without
        # coreutils every version probe written as `env ... timeout` printed nothing.
        for script in sorted(HELPER.parents[2].glob("**/*.sh")):
            text = script.read_text(errors="replace")
            if "ocean-daemon-update-common.sh" not in text:
                continue
            joined = re.sub(r"\\\n", " ", text)
            for line in joined.splitlines():
                code = line.split("#", 1)[0]
                self.assertNotRegex(code, r"\benv\b[^|;&]*\btimeout\b", f"{script}: {line.strip()}")

    def test_without_timeout_or_perl_the_updater_refuses_to_run(self):
        result = self.run_block("echo reached\n", tools=())
        self.assertEqual(result.returncode, 69)
        self.assertIn("timeout (GNU coreutils) or perl is required", result.stderr)
        self.assertNotIn("reached", result.stdout)


if __name__ == "__main__":
    unittest.main()
