#!/usr/bin/env python3
"""Exercise the updater with fixture-only build, network, and service commands."""

from contextlib import contextmanager
import configparser
import json
import os
from pathlib import Path
import plistlib
import re
import signal
import subprocess
import sys
import tempfile
import time
import unittest

SOURCE = Path(__file__).with_name("update-ocean-daemon.sh")
INSTALLER = SOURCE.with_name("install-ocean-daemon-update.sh")
HELPER = SOURCE.parent.parent / "packaging/npm/ocean-daemon-update-common.sh"
LABEL = "dev.risingtides.ocean-daemon"
# Main's history in the fixtures, oldest first. REWRITTEN has none of it.
OLDER, PREVIOUS, TARGET, NEXT = ("5" * 40, "2" * 40, "1" * 40, "3" * 40)
REWRITTEN = "4" * 40


def check(name, conclusion="success", status="completed"):
    return {"name": name, "status": status, "conclusion": conclusion}


BUILD_SCOPE = check("Build scope")
BUILD_OCEAN = check("Build Ocean")
BUILD_SURFACE = check("Build Surface")
SKIPPED_JOB = check("Desktop app on macOS", "skipped")

MOCK = r"""
import json
import os
from pathlib import Path
import plistlib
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
    main = (home / "origin-main").read_text()
    if args[2:4] == ["merge-base", "--is-ancestor"]:
        history = [digit * 40 for digit in "5213"]
        older, newer = (main if ref == "refs/remotes/origin/main" else ref for ref in args[4:])
        sys.exit(older != newer and (older not in history or newer not in history[history.index(older):]))
    if args[2] == "rev-parse" and args[-1] == "origin/main":
        print(main)
    elif args[2] == "rev-parse" and args[-1] == "HEAD":
        print((home / "head").read_text())
    elif args[2] == "checkout":
        (home / "head").write_text(args[-1])
    elif args[2] not in ("rev-parse", "fetch", "status"):
        sys.exit(98)
elif name == "cargo":
    dest = Path(args[args.index("--target-dir") + 1]) / "release/ocean-daemon"
    dest.parent.mkdir(parents=True, exist_ok=True)
    app = os.environ.get("OCEAN_WEB_BUNDLE")
    if app and not Path(app, "index.html").is_file():
        sys.exit(101)
    dest.write_text("#!/bin/sh\necho " + os.environ["OCEAN_BUILD_REVISION"][:12] + ("\n# app" if app else "") + "\n")
    dest.chmod(0o755)
elif name == "df":
    print("Filesystem 1024-blocks Used Available Capacity Mounted on")
    print("/dev/disk 99999999 1", fixture["free_kb"], "1% /")
elif name == "plutil":
    try:
        value = plistlib.loads(Path(args[-1]).read_bytes())
        if args[0] == "-extract" and args[2:5] == ["raw", "-o", "-"]:
            for key in args[1].split("."):
                value = value[int(key) if key.isdigit() else key]
            print(value)
        elif args[0] != "-lint":
            sys.exit(98)
    except Exception:
        sys.exit(1)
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
    elif args[:4] == ["--user", "show", "-p", "Environment"]:
        assignments = map("=".join, fixture["daemon_env"].items())
        print(" ".join(f'"{item}"' if "[" in item else item for item in assignments))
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
            mode = fixture["recovery"] if selected.startswith("2") else fixture["promotion"]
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

    installer = fixture["installer"]
    require((libexec / ".install-lock").is_dir() or installer and args[0] == "print-disabled")
    if args[0] == "print-disabled":
        require(args == ["print-disabled", domain])
        if fixture["override"] == "error":
            sys.exit(17)
        print('disabled services = {')
        for service, override in ((label, fixture["override"]), (label + "-update", fixture["update_override"])):
            if override != "absent":
                print(f'    "{service}" => {override}')
        print('}')
        print('login item associations = {\n    "com.example.helper" => "com.example.app"\n}')
    elif installer:
        # The installer may only touch the update job. "update-job" holds the plist that launchd loaded.
        label += "-update"
        job = home / "update-job"
        plist = home / "Library/LaunchAgents" / (label + ".plist")
        script = libexec / "update/update-ocean-daemon.sh"
        mode = fixture["update_load"]
        if mode not in ("never", "unknown") and script.exists() and script.read_text() == "old updater":
            mode = "success"
        if args == ["print", f"{domain}/{label}"]:
            sys.exit(5 if mode == "unknown" else 0 if job.exists() else 113)
        if args == ["bootout", f"{domain}/{label}"]:
            if not job.exists():
                sys.exit(3)
            job.unlink()
        else:
            require(args == ["bootstrap", domain, str(plist)] and not job.exists())
            if mode == "interrupted":
                (home / "loading").touch()
                deadline = time.monotonic() + 30
                while not (home / "interrupted").exists() and time.monotonic() < deadline:
                    time.sleep(0.02)
            if mode in ("success", "interrupted", "registered"):
                job.write_bytes(plist.read_bytes())
            if mode not in ("success", "interrupted"):
                sys.exit(5)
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
        mode = fixture["recovery"] if selected.startswith("2") else fixture["promotion"]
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
    polls = sum(call[-1].endswith("/metrics") for call in
                map(json.loads, (home / "calls").read_text().splitlines()))
    phase = "locked" if (libexec / ".install-lock").exists() else str(polls)
    observation = fixture["activity"].get(phase, fixture["activity"].get("default", {}))
    if url.startswith("https://api.github.com/") and url.endswith(
        "/commits/" + (home / "origin-main").read_text() + "/check-runs?per_page=100"
    ):
        if fixture["checks"] is None:
            sys.exit(22)
        print(json.dumps({"check_runs": fixture["checks"]}))
    elif url.endswith(("/metrics", "/v1/requests")):
        endpoint = "metrics" if url.endswith("/metrics") else "requests"
        busy = os.environ.get("FIXTURE_BUSY_FILE")
        if endpoint == "metrics" and busy and Path(busy).exists():
            # Busy until the test says otherwise, also while another run restarts the daemon.
            print("ocean_turns_in_flight 1", end="\n200")
            sys.exit()
        if endpoint == "requests" and phase == "locked" and fixture["main_at_promotion"]:
            (home / "origin-main").write_text(fixture["main_at_promotion"])
        if endpoint == "requests" and phase == "locked" and fixture["built_at_promotion"]:
            # Another run finishes its build while this one restarts the daemon.
            (libexec / ("ocean-daemon-" + fixture["built_at_promotion"])).touch(mode=0o755)
            (libexec / "update/pending").write_text(fixture["built_at_promotion"])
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
        if "-w" in args and observation.get("health_transport"):
            sys.exit(observation["health_transport"])
        mode = fixture["recovery"] if rev.startswith("2") else fixture["promotion"]
        endpoint = url.rsplit("/", 1)[-1]
        if mode == "stale-" + endpoint:
            rev = "3" * 12
        body = {"ok": mode != endpoint, "rev": rev}
        if mode == "resting" and endpoint == "ready":
            body.update(ok=False, unready_reason="quota_exhausted", ready_again_at=1_900_000_000)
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


def fixture_home(script):
    return re.sub(r"(?<=\$)HOME\b|(?<=\$\{)HOME\b", "OCEAN_UPDATE_FIXTURE_HOME", script.read_text())


class Fixture(unittest.TestCase):
    @contextmanager
    def updater(self, checks, promotion="success", recovery="success",
                activity=None, idle_wait=30, unload="absent", override="false",
                main_at_promotion=None, built_at_promotion=None, repo_mode=False, kernel="Darwin",
                unit="ocean-rs.service", unit_state="enabled", dead=False,
                on_main=False, managed=True, job_state=None, running_rev=None, guard=None,
                free_kb=20 * 1024 * 1024, updated_ago=None, daemon_env=None, installer=False,
                update_override="absent", update_load="success"):
        repo_mode = repo_mode or installer
        daemon_env = {"ADDED_BY_HAND": "1", **(daemon_env or {})}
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
            script.write_text(fixture_home(SOURCE))
            if installer:
                script = script_dir / INSTALLER.name
                script.write_text(fixture_home(INSTALLER))
                (component / "deploy").mkdir()
                for template in (SOURCE.parent.parent / "deploy").glob("*ocean-daemon-update.*"):
                    (component / "deploy" / template.name).write_bytes(template.read_bytes())
            repo = home / ".local/share/ocean-daemon/src"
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
            (libexec / "launch.sh").write_text("launcher")
            plist = home / f"Library/LaunchAgents/{LABEL}.plist"
            plist.parent.mkdir(parents=True)
            plist.write_bytes(plistlib.dumps({
                "Label": LABEL, "EnvironmentVariables": daemon_env,
                "ProgramArguments": [str(libexec / "launch.sh") if managed else "/ad-hoc/ocean-daemon"],
            }))
            if updated_ago is not None:
                (libexec / "update").mkdir(exist_ok=True)
                (libexec / "update/state.json").write_text(json.dumps({"updated_at": time.strftime(
                    "%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - updated_ago))}))
            (home / "fixture.json").write_text(json.dumps({
                "kernel": kernel, "units": unit.split(), "unit_state": unit_state,
                "managed": managed, "daemon_env": daemon_env, "allow_prelock_health": on_main or dead,
                "checks": checks, "promotion": promotion, "recovery": recovery,
                "activity": activity or {}, "free_kb": free_kb,
                "unload": unload, "override": override, "guard": guard,
                "main_at_promotion": main_at_promotion, "installer": installer,
                "built_at_promotion": built_at_promotion,
                "update_override": update_override, "update_load": update_load,
            }))
            mocks = home / ".cargo/bin"
            mocks.mkdir(parents=True)
            for name in ("git", "cargo", "launchctl", "curl", "uname", "systemctl", "df", "plutil"):
                path = mocks / name
                path.write_text(f"#!{sys.executable}\n" + MOCK)
                path.chmod(0o755)
            timeout = mocks / "timeout"
            timeout.write_text('#!/bin/sh\nshift\nexec "$@"\n')
            timeout.chmod(0o755)

            env = {key: value for key, value in os.environ.items()
                   if not key.startswith("OCEAN_UPDATE_") and key != "GITHUB_TOKEN"}
            env["OCEAN_UPDATE_FIXTURE_HOME"] = str(home)
            env["PATH"] = f"{mocks}:{env['PATH']}"
            env["XDG_CONFIG_HOME"] = str(home / ".config")
            env["OCEAN_UPDATE_HEALTH_TIMEOUT"] = "2"
            env["OCEAN_UPDATE_GUARD_TIMEOUT"] = "4"
            env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = str(idle_wait)
            env["OCEAN_UPDATE_UNLOAD_TIMEOUT"] = "3"
            env["OCEAN_UPDATE_BOOTSTRAP_TIMEOUT"] = "3"
            yield home, libexec, ["/bin/bash", str(script)], env

    def run_update(self, *args, **kwargs):
        with self.updater(*args, **kwargs) as fixture:
            return self.run_once(*fixture)

    def run_once(self, home, libexec, command, env):
        started = time.monotonic()
        completed = subprocess.run(
            command, env=env, capture_output=True, text=True, timeout=60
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

    def launch_calls(self, action):
        return [call for call in self.calls if call[:1] == ["launchctl"] and call[2] == action]

    def builds(self):
        return sum(call[0] == "cargo" for call in self.calls)


class UpdaterFixture(Fixture):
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
        for conclusion in ("failure", "cancelled", "neutral", "skipped"):
            with self.subTest(conclusion=conclusion):
                result = self.run_update([BUILD_OCEAN, check("Build Surface", conclusion)])
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], "checks-failed")
                self.assertFalse(any(call[0] in ("cargo", "launchctl") for call in self.calls))

    def test_successful_required_checks_beside_a_skipped_job_allow_promotion(self):
        for unload, override in (("absent", "absent"), ("unloading", "false")):
            with self.subTest(unload=unload):
                result = self.run_update([BUILD_SCOPE, SKIPPED_JOB, BUILD_OCEAN, BUILD_SURFACE],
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
        # The second run waits with the finished build of the first. A newer main
        # contains that build, so it still lands. Only a rewritten main drops it.
        for main in (TARGET, NEXT, REWRITTEN):
            with self.subTest(main=main):
                with self.updater([BUILD_OCEAN, BUILD_SURFACE], idle_wait=60) as (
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
                            deadline = time.monotonic() + 30
                            while "executing=1" not in output.read_text():
                                self.assertIsNone(run.poll(), output.read_text())
                                self.assertLess(time.monotonic(), deadline, output.read_text())
                                time.sleep(0.02)
                        self.assertFalse((libexec / "update/.lock").exists())
                        (home / "next-main").write_text(main)
                        (home / "next-main").replace(home / "origin-main")
                        for name, run in zip(("a", "b"), runs):
                            (home / f"busy-{name}").unlink()
                            self.assertEqual(run.wait(timeout=30), 0,
                                             (home / f"output-{name}").read_text())
                        self.calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
                        self.assertEqual(self.builds(), 1)
                        dropped = main == REWRITTEN
                        self.assertEqual(len(self.launch_calls("bootout")), 0 if dropped else 1)
                        self.assertEqual((home / "running").read_text(), (PREVIOUS if dropped else TARGET)[:12])
                        status = json.loads((libexec / "update/state.json").read_text())
                        self.assertEqual(status["result"], "skip")
                        self.assertEqual(status["reason"], "target-superseded" if dropped
                                         else "selection-changed-during-run")
                        if dropped:
                            self.assertIn("target-superseded", (home / "output-a").read_text())
                    finally:
                        for run in runs:
                            if run.poll() is None:
                                run.kill()
                                run.wait()

    def test_a_run_leaves_a_held_lock_alone(self):
        for lock in ("update/.lock", ".install-lock"):
            with self.subTest(lock=lock), self.updater([BUILD_OCEAN, BUILD_SURFACE]) as (home, libexec, command, env):
                owner = libexec / lock / "owner"
                owner.parent.mkdir(parents=True)
                owner.write_text(f"{os.getpid()}\n{shown(os.getpid())}")
                result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, 75, result.stderr)
                self.assertTrue(owner.exists())
                self.assertEqual((home / "running").read_text(), PREVIOUS[:12])

    def test_a_run_goes_on_after_one_that_was_killed(self):
        with self.updater([BUILD_OCEAN, BUILD_SURFACE], activity={"locked": {"metrics_delay": 60}}) as (
            home, libexec, command, env
        ):
            with (home / "output").open("w") as log:
                run = subprocess.Popen(command, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            try:
                deadline = time.monotonic() + 30
                while not (libexec / ".install-lock/owner").exists():
                    self.assertIsNone(run.poll(), (home / "output").read_text())
                    self.assertLess(time.monotonic(), deadline, (home / "output").read_text())
                    time.sleep(0.02)
            finally:
                os.killpg(run.pid, signal.SIGKILL)
                run.wait()
            self.assertTrue((libexec / ".install-lock").is_dir())
            fixture = json.loads((home / "fixture.json").read_text())
            (home / "fixture.json").write_text(json.dumps({**fixture, "activity": {}}))
            result = self.run_once(home, libexec, command, env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.status["result"], "installed")
            self.assertEqual(self.running, TARGET[:12])

    def test_main_moves_during_lock_held_idle_recheck(self):
        # A busy main would replace every build before an idle moment, so a newer
        # main no longer drops a finished build that it contains.
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], main_at_promotion=NEXT)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assertEqual(self.running, TARGET[:12])

    def test_main_rewritten_during_lock_held_idle_recheck(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], main_at_promotion=REWRITTEN)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "skip")
        self.assertEqual(self.status["reason"], "target-superseded")
        self.assertEqual(self.running, PREVIOUS[:12])
        self.assertFalse(self.launch_calls("bootout"))

    def test_finished_build_waits_for_an_idle_daemon_while_main_moves(self):
        for kernel in ("Darwin", "Linux"):
            with self.subTest(kernel=kernel), self.updater(
                [BUILD_OCEAN, BUILD_SURFACE], kernel=kernel
            ) as (home, libexec, command, env):
                busy = home / "busy"
                busy.touch()
                env["FIXTURE_BUSY_FILE"] = str(busy)
                pending = libexec / "update/pending"
                for wait in ("0", "2"):
                    self.run_once(home, libexec, command, {**env, "OCEAN_UPDATE_IDLE_MAX_WAIT": wait})
                    self.assertEqual(self.status["reason"], "busy-after-wait")
                    self.assertEqual(self.selected, f"ocean-daemon-{PREVIOUS}")
                    self.assertFalse(any(call[0] == "launchctl" for call in self.calls))
                    self.assertEqual(pending.read_text().strip(), TARGET)
                (home / "origin-main").write_text(NEXT)
                busy.unlink()
                result = self.run_once(home, libexec, command, env)
                self.assertEqual(self.status["result"], "installed", result.stderr)
                self.assertEqual(self.running, TARGET[:12])
                self.run_once(home, libexec, command, env)
                self.assertEqual(self.status["reason"], "updated-recently")
                self.assertEqual(self.builds(), 1)
                self.assertFalse(pending.exists())

    def test_a_build_that_waited_too_long_is_not_built_a_second_time(self):
        # A second build may differ, for example in the web app, and cannot replace the first.
        with self.updater([BUILD_OCEAN, BUILD_SURFACE]) as (home, libexec, command, env):
            busy = home / "busy"
            busy.touch()
            self.write_web_build(home, "mkdir -p $1; touch $1/index.html")
            self.run_once(home, libexec, command,
                          {**env, "FIXTURE_BUSY_FILE": str(busy), "OCEAN_UPDATE_IDLE_MAX_WAIT": "0"})
            self.assertEqual(self.status["reason"], "busy-after-wait")
            os.utime(libexec / "update/pending", (time.time() - 25 * 60 * 60,) * 2)
            self.write_web_build(home, "exit 3")
            result = self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["result"], "installed", result.stderr)
            self.assertEqual(self.builds(), 1)
            self.assertTrue(self.status["web_app"])

    def write_web_build(self, home, commands):
        script = home / ".local/share/ocean-daemon/src/platform/ocean-os/packaging/build-web-bundle.sh"
        script.parent.mkdir(exist_ok=True)
        script.write_text(f'#!/bin/bash\necho "$1" > "{home}/web-folder"\n{commands}\n')
        script.chmod(0o755)

    def test_the_web_app_goes_into_the_daemon(self):
        with self.updater([BUILD_OCEAN, BUILD_SURFACE]) as (home, libexec, command, env):
            self.write_web_build(home, "mkdir -p $1; touch $1/index.html")
            result = self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["result"], "installed", result.stderr)
            self.assertIs(self.status["web_app"], True)
            self.assertIn("# app", (libexec / "current").read_text())
            self.assertEqual(self.builds(), 1)
            folder = Path((home / "web-folder").read_text().strip())
            self.assertFalse(folder.is_relative_to(home / ".local/share/ocean-daemon/src"))
            self.assertFalse(folder.exists())
            (home / "origin-main").write_text(NEXT)
            self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["reason"], "updated-recently")
            self.assertIs(self.status["web_app"], True)

    def test_a_broken_web_app_does_not_keep_a_daemon_away(self):
        for commands, builds, message in (
            ("exit 3", 1, "without the web app: trunk or its Rust target is missing"),
            ("mkdir -p $1; touch $1/half; exit 1", 1, "without the web app: the build of the app failed (1)"),
            (None, 1, "without the web app: the build of the app failed"),
            ("mkdir -p $1; touch $1/refused", 2, "again without the web app"),
        ):
            with self.subTest(commands=commands), self.updater(
                [BUILD_OCEAN, BUILD_SURFACE]
            ) as (home, libexec, command, env):
                if commands:
                    self.write_web_build(home, commands)
                result = self.run_once(home, libexec, command, env)
                self.assertEqual(self.status["result"], "installed", result.stderr)
                self.assertIs(self.status["web_app"], False)
                self.assertFalse(self.rejected)
                self.assertEqual(self.running, TARGET[:12])
                self.assertNotIn("# app", (libexec / "current").read_text())
                self.assertEqual(self.builds(), builds)
                log = (libexec / "update/log").read_text()
                self.assertEqual(sum(message in line for line in log.splitlines()), 1, log)
                self.assertFalse((libexec / "update/web-app").exists())

    def test_waiting_build_is_dropped_when_it_may_not_be_installed(self):
        day = 24 * 60 * 60
        for case, sha, age, main in (("rewritten", TARGET, 0, REWRITTEN), ("rejected", TARGET, 0, NEXT),
                                     ("too old", TARGET, day + 60, NEXT), ("no artifact", TARGET, 0, NEXT),
                                     ("older than installed", OLDER, 0, NEXT), ("not a sha", "../x", 0, NEXT)):
            with self.subTest(case=case), self.updater(
                [BUILD_OCEAN, BUILD_SURFACE]
            ) as (home, libexec, command, env):
                (home / "origin-main").write_text(main)
                pending = libexec / "update/pending"
                pending.write_text(sha)
                os.utime(pending, (time.time() - age,) * 2)
                if case not in ("no artifact", "not a sha"):
                    (libexec / f"ocean-daemon-{sha}").touch(mode=0o755)
                if case == "rejected":
                    (libexec / "update/rejected").mkdir()
                    (libexec / "update/rejected" / sha).touch()
                result = self.run_once(home, libexec, command, env)
                self.assertEqual(self.status["result"], "installed", result.stderr)
                self.assertEqual(self.running, main[:12])
                self.assertEqual(self.builds(), 1)
        with self.updater([], on_main=True) as (home, libexec, command, env):
            pending = libexec / "update/pending"
            pending.write_text(OLDER)
            (libexec / f"ocean-daemon-{OLDER}").touch(mode=0o755)
            self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["reason"], "main-equals-installed")
            self.assertFalse(pending.exists())

    def test_waiting_build_younger_than_a_day_needs_no_new_check(self):
        with self.updater(None) as (home, libexec, command, env):
            (home / "origin-main").write_text(NEXT)
            pending = libexec / "update/pending"
            pending.write_text(TARGET)
            os.utime(pending, (time.time() - 23 * 60 * 60,) * 2)
            (libexec / f"ocean-daemon-{TARGET}").touch(mode=0o755)
            result = self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["result"], "installed", result.stderr)
            self.assertEqual(self.running, TARGET[:12])
            self.assertEqual(self.builds(), 0)

    def test_new_build_starts_six_hours_after_the_last_update(self):
        for hours, dead, builds in ((5, False, 0), (7, False, 1), (-1, False, 1), (5, True, 1)):
            with self.subTest(hours=hours, dead=dead):
                result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], updated_ago=hours * 60 * 60, dead=dead)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.builds(), builds)
                self.assertEqual(self.running, (TARGET if builds else PREVIOUS)[:12])
                if not builds:
                    self.assertEqual(self.status["reason"], "updated-recently")
                    self.assertEqual(self.status["target_sha"], TARGET)
                    self.assertFalse(any(call[0] == "launchctl" for call in self.calls))
        with self.updater([BUILD_OCEAN, BUILD_SURFACE], updated_ago=60 * 60) as (home, libexec, command, env):
            self.run_once(home, libexec, command, {**env, "OCEAN_UPDATE_MIN_AGE": "1800"})
            self.assertEqual(self.status["result"], "installed")

    def test_low_disk_starts_no_build(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], free_kb=10 * 1024 * 1024 - 1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], "disk-low")
        self.assertEqual(self.builds(), 0)
        self.assertFalse(self.rejected)

    def test_dead_daemon_comes_back_when_main_cannot_be_built(self):
        green = [BUILD_OCEAN, BUILD_SURFACE]
        for kernel, reason, checks in (
            ("Darwin", "checks-pending", [BUILD_OCEAN]),
            ("Linux", "checks-failed", [BUILD_OCEAN, check("Build Surface", "failure")]),
            ("Darwin", "checks-unknown", None),
            ("Linux", "sha-rejected", green),
            ("Darwin", "disk-low", green),
        ):
            for dead in (True, False):
                with self.subTest(reason=reason, dead=dead), self.updater(
                    checks, kernel=kernel, dead=dead, free_kb=1 if reason == "disk-low" else 20 * 1024 * 1024
                ) as (home, libexec, command, env):
                    if reason == "sha-rejected":
                        (libexec / "update/rejected").mkdir()
                        (libexec / "update/rejected" / TARGET).touch()
                    result = self.run_once(home, libexec, command, env)
                    self.assertEqual(self.builds(), 0)
                    self.assertEqual(self.running, PREVIOUS[:12])
                    if dead:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(self.status["reason"], "unreachable-daemon-recovered")
                    else:
                        self.assertEqual(result.returncode, 75 if reason == "checks-unknown" else 0, result.stderr)
                        self.assertEqual(self.status["reason"], reason)
                        self.assertFalse(self.launch_calls("bootout") or self.systemd_calls("stop"))

    def test_overloaded_daemon_is_restarted_only_for_a_new_version(self):
        refused, timeout = ({f"{endpoint}_transport": code for endpoint in ("metrics", "requests", "health")}
                            for code in (7, 28))
        green = [BUILD_OCEAN, BUILD_SURFACE]
        for reason, checks, updated_ago, activity in (
            ("checks-pending", [BUILD_OCEAN], None, {"default": timeout}),
            ("updated-recently", green, 60 * 60, {"default": timeout}),
            ("busy-after-wait", [BUILD_OCEAN], None, {"1": refused, "default": timeout}),
            ("busy-at-promotion", [BUILD_OCEAN], None, {"locked": timeout, "default": refused}),
            ("unreachable-daemon-recovered", green, None, {"default": timeout}),
        ):
            with self.subTest(reason=reason):
                result = self.run_update(checks, activity=activity, updated_ago=updated_ago, idle_wait=3)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.status["reason"], reason)
                updated = reason == "unreachable-daemon-recovered"
                self.assertEqual(self.builds(), updated)
                self.assertEqual(len(self.launch_calls("bootout")), updated)
                self.assertEqual(self.running, (TARGET if updated else PREVIOUS)[:12])

    def test_recovery_keeps_the_build_of_another_run(self):
        with self.updater([BUILD_OCEAN], dead=True, built_at_promotion=TARGET) as (home, libexec, command, env):
            self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["result"], "recovered")
            self.assertEqual(self.running, PREVIOUS[:12])
            result = self.run_once(home, libexec, command, env)
            self.assertEqual(self.status["result"], "installed", result.stderr)
            self.assertEqual(self.running, TARGET[:12])
            self.assertEqual(self.builds(), 0)

    def test_daemon_that_comes_back_by_itself_is_not_restarted(self):
        result = self.run_update([BUILD_OCEAN], activity={
            "1": {"metrics_transport": 7, "requests_transport": 7, "health_transport": 7},
        })
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["reason"], "checks-pending")
        self.assertEqual(self.status["target_sha"], TARGET)
        self.assertFalse(self.launch_calls("bootout"))

    def test_daemon_on_another_address_is_not_taken_for_dead(self):
        for kernel, address in (("Darwin", "127.0.0.1:4999"), ("Linux", "127.0.0.1:4999"), ("Linux", "[::1]:4999"),
                                ("Darwin", "127.0.0.1:4999, 192.0.2.1:4999"), ("Linux", "127.0.0.1:4999,192.0.2.1:4999")):
            with self.subTest(kernel=kernel, address=address):
                self.run_update([BUILD_OCEAN, BUILD_SURFACE], kernel=kernel, daemon_env={"OCEAN_BIND": address})
                self.assertEqual(self.status["result"], "installed")
                asked = {call[-1].split("/")[2] for call in self.calls if call[0] == "curl"}
                self.assertEqual(asked, {"api.github.com", address.split(",")[0]})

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

    def test_a_login_at_its_limit_does_not_reject_a_new_version(self):
        result = self.run_update([BUILD_OCEAN, BUILD_SURFACE], promotion="resting")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.status["result"], "installed")
        self.assertEqual(self.selected, f"ocean-daemon-{TARGET}")
        self.assertFalse(self.rejected)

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
                                             dead=True, on_main=on_main)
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
        for managed in (True, False):
            with self.subTest(managed=managed), self.updater(
                [], kernel="Linux", installer=True, managed=managed
            ) as (home, libexec, command, env):
                result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 0 if managed else 64, result.stderr)
                calls = [json.loads(line) for line in (home / "calls").read_text().splitlines()]
                self.assertFalse(any(call[0] == "systemctl" and call[3] in ("stop", "restart")
                                     for call in calls))
                self.assertFalse((libexec / ".install-lock").exists())
                if managed:
                    units = home / ".config/systemd/user"
                    self.assertTrue((units / "ocean-daemon-update.service").is_file())
                    timer = (units / "ocean-daemon-update.timer").read_text()
                    self.assertIn("OnUnitInactiveSec=20min", timer)
                    self.assertIn("RandomizedDelaySec=5min", timer)
                    self.assertEqual((libexec / "update" / HELPER.name).read_bytes(), HELPER.read_bytes())
                    self.assertIn(["systemctl", PREVIOUS, "--user", "enable", "--now",
                                   "ocean-daemon-update.timer"], calls)


class MacScheduleInstaller(Fixture):
    """install-ocean-daemon-update.sh on a Mac. The mock refuses every call about the daemon's own job."""

    SECRET = "fixture-token"

    @contextmanager
    def installer(self, old_job=True, loaded=True, **options):
        with self.updater([], installer=True, **options) as (home, libexec, command, env):
            self.home, self.libexec, self.command, self.env = home, libexec, command, env
            agents = home / "Library/LaunchAgents"
            self.plist = agents / f"{LABEL}-update.plist"
            self.script = libexec / "update" / SOURCE.name
            self.helper = libexec / "update" / HELPER.name
            self.job = home / "update-job"
            self.lock = libexec / ".install-lock"
            self.script.parent.mkdir()
            if old_job:
                self.plist.write_bytes(plistlib.dumps({
                    "Label": LABEL + "-update", "EnvironmentVariables": {"GITHUB_TOKEN": self.SECRET}}))
                self.script.write_text("old updater")
                (home / "old-helper").touch()
                self.helper.symlink_to(home / "old-helper")
                if loaded:
                    self.job.write_bytes(self.plist.read_bytes())
            daemon = [agents / f"{LABEL}.plist", libexec / "launch.sh", home / "job", home / "running"]
            before = [path.read_bytes() for path in daemon], os.readlink(libexec / "current")
            yield
            self.assertEqual(([path.read_bytes() for path in daemon], os.readlink(libexec / "current")), before)
            self.assertFalse((home / "violation").exists())

    def state(self):
        """The update job on disk and in launchd, and whatever an install must clean up."""
        return [(path.is_symlink(), path.read_bytes()) if path.exists() else None
                for path in (self.plist, self.script, self.helper, self.job)] + [
            self.lock.exists(), *self.libexec.glob("update/.install.*"), *self.home.glob("**/*.tmp")]

    def install(self, status):
        result = subprocess.run(self.command, env=self.env, capture_output=True, text=True, timeout=60)
        self.output = result.stdout + result.stderr
        self.assertEqual(result.returncode, status, self.output)
        self.assertNotIn(self.SECRET, self.output)

    def test_installs_and_loads_the_job(self):
        with self.installer(old_job=False):
            self.install(0)
            loaded = plistlib.loads(self.job.read_bytes())
            self.assertEqual(self.job.read_bytes(), self.plist.read_bytes())
            self.assertEqual(loaded["Label"], LABEL + "-update")
            self.assertEqual(loaded["ProgramArguments"], [str(self.script)])
            self.assertEqual(loaded["StartInterval"], 600)
            self.assertNotIn(b"__OCEAN_", self.job.read_bytes())
            self.assertEqual(self.script.read_text(), fixture_home(SOURCE))
            self.assertTrue(os.access(self.script, os.X_OK))
            self.assertEqual(self.helper.read_bytes(), HELPER.read_bytes())
            self.assertEqual(self.state()[4:], [False])

    def test_refresh_keeps_the_variables_of_the_installed_job(self):
        with self.installer():
            self.install(0)
            variables = plistlib.loads(self.job.read_bytes())["EnvironmentVariables"]
            self.assertEqual(variables["GITHUB_TOKEN"], self.SECRET)
            self.assertIn("OCEAN_UPDATE_REPO", variables)
            self.assertEqual(self.script.read_text(), fixture_home(SOURCE))
            self.assertEqual(self.state()[4:], [False])

    def test_failed_load_puts_the_previous_job_back(self):
        for load in ("refused", "registered"):
            for options in ({}, {"loaded": False}, {"old_job": False}):
                with self.subTest(load=load, **options), self.installer(update_load=load, **options):
                    before = self.state()
                    self.install(70)
                    self.assertEqual(self.state(), before)
                    self.assertIn("as it was before", self.output)

    def test_unproven_recovery_keeps_a_copy_of_the_previous_files(self):
        with self.installer(update_load="never"):
            before = self.state()
            self.install(70)
            backup, = self.libexec.glob("update/.install.*")
            self.assertEqual(self.state(), [*before[:3], None, False, backup])
            self.assertIn(f"FATAL: cannot prove that the previous update schedule is back; its files are in {backup}/old",
                          self.output)
            self.assertEqual((backup / "old" / self.plist.name).read_bytes(), self.plist.read_bytes())
            self.assertEqual(backup.stat().st_mode & 0o777, 0o700)

    def test_interrupted_install_puts_the_previous_job_back(self):
        with self.installer(update_load="interrupted"):
            before = self.state()
            run = subprocess.Popen(self.command, env=self.env, stderr=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 30
                while not (self.home / "loading").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.02)
                run.terminate()
                (self.home / "interrupted").touch()
                self.assertEqual(run.wait(timeout=30), 128 + signal.SIGTERM)
            finally:
                if run.poll() is None:
                    run.kill()
                    run.wait()
            self.assertEqual(self.state(), before)

    def test_refusals_change_nothing(self):
        def edit_template(old, new):
            template = Path(self.command[-1]).parent.parent / "deploy" / self.plist.name
            template.write_text(template.read_text().replace(old, new))

        for case, status, options, prepare in (
            ("disabled daemon", 69, {"override": "disabled"}, None),
            ("disabled update job", 75, {"update_override": "disabled"}, None),
            ("daemon runs another program", 64, {"managed": False}, None),
            ("missing daemon", 64, {}, lambda: (self.libexec / f"ocean-daemon-{PREVIOUS}").unlink()),
            ("lock held", 75, {}, lambda: self.lock.mkdir()),
            ("unknown job state", 70, {"update_load": "unknown"}, None),
            ("loaded without its plist", 70, {}, lambda: self.plist.unlink()),
            ("unreadable installed plist", 70, {}, lambda: self.plist.write_text("not a plist")),
            ("broken template", 70, {}, lambda: edit_template("</dict>", "")),
            ("leftover placeholder", 70, {}, lambda: edit_template(".log", "__OCEAN_LOG__")),
        ):
            with self.subTest(case=case), self.installer(**options):
                if prepare:
                    prepare()
                before = self.state()
                self.install(status)
                self.assertEqual(self.state(), before)
                calls = [json.loads(line) for line in (self.home / "calls").read_text().splitlines()]
                self.assertLessEqual({call[2] for call in calls if call[0] == "launchctl"}, {"print", "print-disabled"})


def shown(pid):
    """The command line of a program, as a lock names it."""
    command = ["ps", "-ww", "-o", "command=", "-p", str(pid)]
    return subprocess.check_output(command, env={**os.environ, "LC_ALL": "C"}, text=True).strip()


class Locks(unittest.TestCase):
    def test_a_lock_counts_only_while_its_program_runs(self):
        with subprocess.Popen(["/bin/sleep", "60"]) as ended:
            ended_command = shown(ended.pid)
            ended.kill()
        me = os.getpid()
        for case, owner, days, held in (
            ("runs", f"{me}\n{shown(me)}", 2, True),
            ("ended", f"{ended.pid}\n{ended_command}", 0, False),
            ("another program has its number", f"{me}\n{ended_command}", 0, False),
            ("not written to its end", "", 0, False),
            ("of an older version", None, 0, True),
            ("of an older version that ended", None, 2, False),
        ):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                lock = Path(tmp) / "lock"
                lock.mkdir()
                if owner is not None:
                    (lock / "owner").write_text(owner)
                made = time.time() - days * 24 * 60 * 60
                os.utime(lock, (made, made))
                script = 'source "$1"; take_lock "$2" || exit 75; cat "$2/owner"; release_lock "$2"'
                command = ["/bin/bash", "-c", script, "_", str(HELPER), str(lock)]
                result = subprocess.run(command, capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 75 if held else 0, result.stderr)
                self.assertEqual(lock.exists(), held)
                if held:
                    self.assertEqual([path.read_text() for path in lock.iterdir()], [owner] if owner else [])
                else:
                    self.assertIn(str(lock), result.stdout.partition("\n")[2])

    def test_a_lock_holds_whatever_the_language_of_the_terminal(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "lock"
            holder = Path(tmp) / "é.sh"
            holder.write_text(
                'source "$1"; take_lock "$2" || exit 3\n'
                'LC_ALL="$3" /bin/bash -c \'source "$1"; ! take_lock "$2"\' _ "$1" "$2"\n')
            other = "en_US.UTF-8" if sys.platform == "darwin" else "C.UTF-8"
            command = ["/bin/bash", str(holder), str(HELPER), str(lock), other]
            result = subprocess.run(command, env={**os.environ, "LC_ALL": "C"},
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_lock_that_cannot_name_its_program_is_not_left_behind(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "lock"
            (Path(tmp) / "sitecustomize.py").write_text(
                "import pathlib\n"
                "def full(path, _text):\n"
                "    path.touch()\n"
                "    raise OSError(28, 'No space left on device')\n"
                "pathlib.Path.write_text = full\n")
            command = ["/bin/bash", "-c", 'source "$1"; take_lock "$2"', "_", str(HELPER), str(lock)]
            result = subprocess.run(command, env={**os.environ, "PYTHONPATH": tmp},
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 1)
            self.assertIn("No space left on device", result.stderr)
            self.assertFalse(lock.exists())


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

    def test_the_daemons_unit_fits_the_updater_and_leaves_commands_in_the_background(self):
        unit = configparser.ConfigParser(interpolation=None)
        unit.optionxform = str
        unit.read_string((SOURCE.parent.parent / "deploy/ocean-daemon.service").read_text())
        service = unit["Service"]
        self.assertEqual(service["ExecStart"], "%h/.local/libexec/ocean-daemon/current")
        self.assertEqual(service["WorkingDirectory"], "%h")
        self.assertEqual(service["Restart"], "always")
        self.assertEqual(service["KillMode"], "process")
        self.assertEqual(unit["Install"]["WantedBy"], "default.target")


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
