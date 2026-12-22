#!/usr/bin/env python3
"""Test package updates with disposable processes and fixture-only supervisors."""

import fcntl
import json
import os
import plistlib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest

PACKAGE = Path(__file__).resolve().parents[1] / "packaging/npm"
OLD = "2" * 40
NEW = "1" * 40
LABEL = "dev.risingtides.ocean-daemon"
UPDATE_LABEL = "dev.risingtides.ocean-update"

MOCK = r"""
import json
import os
from pathlib import Path
import sys

home = Path(os.environ["HOME"])
name = Path(sys.argv[0]).name
args = sys.argv[1:]
state = json.loads((home / "config").read_text())
running = home / "running"
current = home / ".local/libexec/ocean-daemon/current"
binary = home / "global/@kingmaker-systems/ocean/bin/ocean-daemon"
selected = current.resolve().name.removeprefix("ocean-daemon-")
pid = int(state["pid"])
domain = f"gui/{os.getuid()}"
label = "dev.risingtides.ocean-daemon"
job = f"{domain}/{label}"
update_job = f"{domain}/dev.risingtides.ocean-update"
schedule = home / "scheduled"
with (home / "calls").open("a") as trace:
    trace.write(json.dumps([name, *args]) + "\n")

def restart():
    assert (current.parent / ".install-lock").is_dir()
    running.write_text("3" * 40 if selected.startswith("1") and state["fail"] else selected)

if name == "npm":
    if args == ["root", "-g"]:
        print(home / "global")
    elif args == ["view", "@kingmaker-systems/ocean@latest", "version"]:
        assert os.environ["CI"] == "1" and sys.stdin.read() == ""
        print(state["latest"])
    else:
        assert args == ["install", "-g", "@kingmaker-systems/ocean@latest"]
        assert sys.stdin.read() == ""
        if state["install_fails"]:
            print("private registry diagnostic", file=sys.stderr)
            sys.exit(1)
elif name == "bun":
    if args == ["pm", "bin", "-g"]:
        print(home / "global-bin")
    elif args == ["info", "@kingmaker-systems/ocean@latest", "--json"]:
        assert os.environ["CI"] == "1" and sys.stdin.read() == ""
        print(json.dumps({"version": state["latest"]}))
    else:
        assert args == ["add", "-g", "@kingmaker-systems/ocean@latest"]
elif name == "uname":
    assert args == ["-s"]
    print("Linux" if state["manager"] == "systemd" else "Darwin")
elif name == "lsof":
    if args == ["-nP", "-iTCP:4780", "-sTCP:LISTEN", "-t"]:
        print(pid)
        if state["ambiguous"]:
            print(pid + 1)
    else:
        assert args == ["-nP", "-a", "-p", str(pid), "-d", "txt", "-Fn"]
        path = current.resolve() if state["manager"] else binary.resolve()
        print(f"n{path}" + (" (deleted)" if state["unlinked"] else ""))
elif name == "readlink":
    if args == [f"/proc/{pid}/exe"]:
        print(current.resolve())
    else:
        assert len(args) == 1
        print(os.readlink(args[0]))
elif name == "curl":
    assert args[-1].startswith("http://127.0.0.1:4780/")
    endpoint = args[-1].split("4780/")[-1]
    if endpoint == "health":
        revision = running.read_text()
        if not revision:
            sys.exit(22)
        health = {"ok": True, "service": "ocean-daemon", "rev": revision[:12],
                  "release": "0.2.2" if revision.startswith("2") else "0.2.3"}
        if not (state["legacy"] and revision.startswith("2")):
            health["revision"] = revision
        if state["guard"]:
            # One state per answer; the last one stays.
            seen = home / "guard-answers"
            count = int(seen.read_text()) if seen.exists() else 0
            seen.write_text(str(count + 1))
            guard = state["guard"]
            health["delete_guard"] = {"state": guard[min(count, len(guard) - 1)]}
        print(json.dumps(health))
    elif endpoint == "metrics":
        print("ocean_turns_in_flight 0\n200", end="")
    elif endpoint == "v1/requests":
        requests = [{"request_id": str(i), "state": status} for i, status in
                    enumerate(["cancelled", "completed", "errored"])]
        observations = (home / "calls").read_text().count("4780/v1/requests")
        if state["busy"] or (state["busy_on_recheck"] and observations > 1):
            requests.append({"request_id": "pending", "state": "queued"})
        print(json.dumps({"ok": True, "requests": requests}) + "\n200", end="")
    else:
        sys.exit(98)
elif name == "launchctl":
    if args == ["print", update_job]:
        sys.exit(0 if schedule.exists() else 113)
    elif args == ["print", f"{job}-update"]:
        sys.exit(0 if state["source_loaded"] else 113)
    elif args == ["bootout", update_job]:
        schedule.unlink()
    elif args == ["bootstrap", domain, str(home / "Library/LaunchAgents/dev.risingtides.ocean-update.plist")]:
        assert not schedule.exists()
        schedule.touch()
    elif args == ["print", job]:
        if state["manager"] != "launchd" or not running.read_text():
            sys.exit(113)
        print(f"    pid = {pid}")
    elif args == ["print-disabled", domain]:
        print("disabled services = {\n}")
    elif args == ["bootout", job]:
        assert state["manager"] == "launchd"
        running.write_text("")
    elif args == ["bootstrap", domain, str(home / "Library/LaunchAgents" / (label + ".plist"))]:
        assert state["manager"] == "launchd" and not running.read_text()
        restart()
    else:
        sys.exit(98)
elif name == "systemctl":
    assert state["manager"] == "systemd"
    if args == ["--user", "is-active", "--quiet", "ocean-daemon-update.timer"]:
        sys.exit(0 if state["source_loaded"] else 3)
    elif args == ["--user", "enable", "--now", "ocean-update.timer"]:
        schedule.touch()
    elif args == ["--user", "disable", "--now", "ocean-update.timer"]:
        schedule.unlink()
    elif args in (["--user", "daemon-reload"], ["--user", "stop", "ocean-update.service"]):
        pass
    elif args[-1] != "ocean-daemon.service":
        sys.exit(98)
    elif args[:-1] == ["--user", "show", "-p", "MainPID", "--value"]:
        print(pid)
    elif args[:-1] == ["--user", "show", "-p", "LoadState", "--value"]:
        print("loaded")
    elif args[:-1] == ["--user", "show", "-p", "UnitFileState", "--value"]:
        print("enabled")
    elif args[:-1] == ["--user", "show", "-p", "ActiveState", "--value"]:
        print("inactive" if not running.read_text() else "active")
    elif args[:-1] == ["--user", "stop"]:
        running.write_text("")
    elif args[:-1] == ["--user", "reset-failed"]:
        pass
    elif args[:-1] == ["--user", "restart"]:
        restart()
    else:
        sys.exit(98)
else:
    sys.exit(98)
"""


class PackageUpdater(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="ocean-package-update-")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.package = self.home / "global/@kingmaker-systems/ocean"
        (self.package / "bin").mkdir(parents=True)
        self.script = self.package / "ocean-update.sh"
        shutil.copy2(PACKAGE / self.script.name, self.script)
        self.helper = self.package / "ocean-daemon-update-common.sh"
        shutil.copy2(PACKAGE / self.helper.name, self.helper)
        (self.package / "package.json").write_text(json.dumps(
            {"name": "@kingmaker-systems/ocean", "oceanRevision": NEW, "version": "0.2.3"}
        ))
        self.running = self.home / "running"
        self.running.write_text(OLD)
        self.binary = self.package / "bin/ocean-daemon"
        self.binary.write_text(f"#!/bin/sh\nprintf '%s' '{NEW}' > \"$HOME/running\"\n")
        self.binary.chmod(0o755)

        self.old_process = subprocess.Popen(["/bin/sleep", "120"])
        self.addCleanup(self.stop_fixture)
        # Reap promptly after the updater sends TERM.
        self.reaper = threading.Thread(target=self.old_process.wait, daemon=True)
        self.reaper.start()

        mocks = self.home / "mocks"
        mocks.mkdir()
        for name in ("npm", "uname", "curl", "lsof", "readlink", "launchctl", "systemctl"):
            command = mocks / name
            command.write_text(f"#!{sys.executable}\n" + MOCK)
            command.chmod(0o755)
        for name in ("awk", "bash", "cmp", "dirname", "find", "grep", "id", "install", "ln",
                     "mkdir", "mktemp", "ps", "python3", "rm", "rmdir", "sleep", "sort"):
            (mocks / name).symlink_to(shutil.which(name))
        timeout = mocks / "timeout"
        timeout.write_text('#!/bin/sh\nshift\nexec "$@"\n')
        timeout.chmod(0o755)
        self.mocks = mocks
        self.env = {"PATH": str(mocks), "HOME": str(self.home), "OCEAN_UPDATE_IDLE_MAX_WAIT": "3",
                    "OCEAN_UPDATE_HEALTH_TIMEOUT": "2", "OCEAN_UPDATE_GUARD_TIMEOUT": "4"}
        self.settings = {"manager": "", "pid": self.old_process.pid, "busy": False,
                         "fail": False, "ambiguous": False, "legacy": False, "unlinked": False,
                         "busy_on_recheck": False, "source_loaded": False,
                         "latest": "0.2.3", "install_fails": False, "guard": None}

    def stop_fixture(self):
        if self.old_process.poll() is None:
            self.old_process.terminate()
        self.reaper.join(timeout=5)

    def update(self, *flags, **settings):
        return self.invoke(*(flags or ("--no-schedule",)), **settings)

    def invoke(self, *flags, **settings):
        self.settings.update(settings)
        (self.home / "config").write_text(json.dumps(self.settings))
        return subprocess.run(["/bin/bash", str(self.script), *flags], env=self.env,
                              capture_output=True, text=True, timeout=15)

    def calls(self, tool):
        return [call[1:] for call in map(json.loads, (self.home / "calls").read_text().splitlines())
                if call[0] == tool]

    def start_in_an_ocean_shell(self):
        """Put a delete guard first on the search path, and return the path without it."""
        guard = self.home / "guard/bin"
        guard.mkdir(parents=True)
        (guard / "ocean-delete-guard").touch()
        clean_path = self.env["PATH"]
        self.env["PATH"] = f"{guard}:{clean_path}"
        return clean_path

    def supervise(self):
        libexec = self.home / ".local/libexec/ocean-daemon"
        libexec.mkdir(parents=True)
        previous = libexec / f"ocean-daemon-{OLD}"
        previous.write_bytes(b"previous release")
        previous.chmod(0o755)
        current = libexec / "current"
        current.symlink_to(previous.name)
        plist = self.home / "Library/LaunchAgents" / f"{LABEL}.plist"
        plist.parent.mkdir(parents=True)
        plist.touch()
        return current

    def test_launchagent_install_replace_and_remove(self):
        self.running.write_text(NEW)
        clean_path = self.start_in_an_ocean_shell()
        plist = self.home / "Library/LaunchAgents" / f"{UPDATE_LABEL}.plist"
        result = self.update()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(plist.exists())
        for _ in range(2):
            result = self.invoke()
            self.assertEqual(result.returncode, 0, result.stderr)
            job = plistlib.loads(plist.read_bytes())
            self.assertEqual(job["Label"], UPDATE_LABEL)
            self.assertEqual(job["StartInterval"], 1800)
            self.assertIs(job["RunAtLoad"], True)
            self.assertEqual(job["ProgramArguments"], [str(self.script), "--auto"])
            self.assertEqual(job["EnvironmentVariables"]["PATH"], clean_path)
            self.assertEqual(list(plist.parent.iterdir()), [plist])
        domain = f"gui/{os.getuid()}"
        self.assertEqual([c for c in self.calls("launchctl") if c[0] == "bootstrap"],
                         [["bootstrap", domain, str(plist)]] * 2)
        self.assertEqual([c for c in self.calls("launchctl") if c[0] == "bootout"],
                         [["bootout", f"{domain}/{UPDATE_LABEL}"]])
        installs = self.calls("npm")
        for _ in range(2):
            result = self.update("--unschedule")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(plist.exists())
            self.assertFalse((self.home / "scheduled").exists())
        self.assertEqual(self.calls("npm"), installs)

    def test_systemd_timer_install_replace_and_remove(self):
        self.running.write_text(NEW)
        clean_path = self.start_in_an_ocean_shell()
        self.env["XDG_CONFIG_HOME"] = str(self.home / "xdg config")
        directory = self.home / "xdg config/systemd/user"
        timer = directory / "ocean-update.timer"
        service = directory / "ocean-update.service"
        for _ in range(2):
            result = self.invoke(manager="systemd")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(set(directory.iterdir()), {timer, service})
            self.assertIn("OnCalendar=*-*-* *:00,30:00", timer.read_text())
            self.assertIn("WantedBy=timers.target", timer.read_text())
            self.assertIn(f'ExecStart=:"{self.script}" --auto', service.read_text())
            self.assertIn(f'Environment="PATH={clean_path}"', service.read_text())
        self.assertEqual([call for call in self.calls("systemctl") if "is-active" not in call], [
            ["--user", "daemon-reload"], ["--user", "enable", "--now", "ocean-update.timer"],
        ] * 2)
        result = self.update("--unschedule")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(list(directory.iterdir()), [])
        self.assertFalse((self.home / "scheduled").exists())
        self.assertEqual(self.calls("systemctl")[-3:], [
            ["--user", "disable", "--now", "ocean-update.timer"],
            ["--user", "stop", "ocean-update.service"], ["--user", "daemon-reload"],
        ])

    def test_source_daemon_updater_keeps_ownership(self):
        current = self.supervise()
        source = self.home / "Library/LaunchAgents" / f"{LABEL}-update.plist"
        for installed in (False, True):
            with self.subTest(installed=installed):
                if installed:
                    source.touch()
                result = self.invoke(manager="launchd", source_loaded=not installed)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("TUI-only", result.stdout)
                result = self.update("--auto")
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
                self.assertEqual(current.resolve().name, f"ocean-daemon-{OLD}")
        self.assertEqual(self.calls("curl"), [])
        self.assertTrue(source.exists())
        self.assertTrue((source.parent / f"{UPDATE_LABEL}.plist").exists())
        self.assertIsNone(self.old_process.poll())

    def test_linux_source_timer_keeps_daemon_ownership(self):
        current = self.supervise()
        source = self.home / ".config/systemd/user/ocean-daemon-update.timer"
        source.parent.mkdir(parents=True)
        for installed in (False, True):
            with self.subTest(installed=installed):
                if installed:
                    source.touch()
                result = self.update(manager="systemd", source_loaded=not installed)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("TUI-only", result.stdout)
                self.assertEqual(current.resolve().name, f"ocean-daemon-{OLD}")
        self.assertEqual(self.calls("curl"), [])
        self.assertFalse(any("restart" in call or "stop" in call for call in self.calls("systemctl")))

    def test_auto_is_quiet_when_current_and_logs_outcomes(self):
        self.supervise()
        for manager, path in (("launchd", "Library/Logs/ocean-update.log"),
                              ("systemd", ".local/state/ocean/update.log")):
            with self.subTest(manager=manager):
                self.running.write_text(NEW)
                result = self.update("--auto", manager=manager)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
                logfile = self.home / path
                self.assertEqual(logfile.read_text(), "")
                self.assertNotIn(["install", "-g", "@kingmaker-systems/ocean@latest"], self.calls("npm"))
                self.running.write_text(OLD)
                self.env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = "1"
                result = self.update("--auto", busy=True)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
                # Even with a current package, an older daemon still gets checked.
                self.assertIn("daemon busy, will retry", logfile.read_text())
                result = self.update("--auto", latest="0.2.4", install_fails=True)
                self.assertEqual((result.returncode, result.stdout, result.stderr), (1, "", ""))
                self.assertIn("Ocean package install failed via npm", logfile.read_text())
                self.assertNotIn("private registry diagnostic", logfile.read_text())
                self.assertFalse((self.home / "scheduled").exists())
                (self.home / "calls").unlink()
                self.settings.update(latest="0.2.3", install_fails=False)

    def test_auto_skips_an_update_in_progress(self):
        lock = self.home / ".local/state/ocean/update.lock"
        lock.parent.mkdir(parents=True)
        with lock.open("w") as holder:
            fcntl.flock(holder, fcntl.LOCK_EX)
            result = self.update("--auto")
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
            self.assertEqual(self.calls("npm"), [])

    def test_idle_restarts_only_the_unsupervised_listener(self):
        with subprocess.Popen(["/bin/sleep", "120"]) as unrelated:
            try:
                result = self.update()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), "updated daemon 0.2.2 → 0.2.3")
                self.assertEqual(self.old_process.wait(timeout=2), -15)
                self.assertIsNone(unrelated.poll())
                self.assertEqual(self.running.read_text(), NEW)
            finally:
                if unrelated.poll() is None:
                    unrelated.terminate()

    def test_busy_defers_and_retries_after_requests_finish(self):
        self.env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = "1"
        result = self.update(busy=True)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "daemon busy, will retry"))
        self.assertIsNone(self.old_process.poll())
        self.assertEqual(self.running.read_text(), OLD)
        self.env["OCEAN_UPDATE_IDLE_MAX_WAIT"] = "3"
        result = self.update(busy=False, unlinked=True)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "updated daemon 0.2.2 → 0.2.3"))
        self.assertEqual(self.old_process.wait(timeout=2), -15)

    def test_busy_final_observation_prevents_restart(self):
        result = self.update(busy_on_recheck=True)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "daemon busy, will retry"))
        self.assertIsNone(self.old_process.poll())
        self.assertEqual(self.running.read_text(), OLD)

    def test_launchagent_promotes_release_and_accepts_pre_revision_health(self):
        current = self.supervise()
        result = self.update(manager="launchd", legacy=True)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "updated daemon 0.2.2 → 0.2.3"))
        self.assertEqual(current.resolve().name, f"ocean-daemon-{NEW}")
        self.assertEqual(current.read_bytes(), self.binary.read_bytes())
        self.assertIsNone(self.old_process.poll())

    def test_failed_launchagent_health_rolls_back_to_exact_link(self):
        current = self.supervise()
        result = self.update(manager="launchd", fail=True)
        self.assertEqual((result.returncode, result.stdout.strip()),
                         (1, "daemon update failed; rolled back to 0.2.2"))
        self.assertEqual(os.readlink(current), f"ocean-daemon-{OLD}")
        self.assertEqual(self.running.read_text(), OLD)
        self.assertIsNone(self.old_process.poll())

    def test_broken_delete_guard_rolls_back(self):
        current = self.supervise()
        result = self.update(manager="launchd", guard=["broken"])
        self.assertEqual((result.returncode, result.stdout.strip()),
                         (1, "daemon update failed; rolled back to 0.2.2"))
        self.assertEqual(os.readlink(current), f"ocean-daemon-{OLD}")
        self.assertEqual(self.running.read_text(), OLD)

    def test_scheduled_runs_try_a_broken_delete_guard_once(self):
        self.supervise()
        stops = lambda: sum(call[0] == "bootout" for call in self.calls("launchctl"))
        result = self.update("--auto", manager="launchd", guard=["broken"])
        self.assertEqual(result.returncode, 1)
        self.assertEqual(stops(), 2)  # The old version, then the new one.
        result = self.update("--auto")
        self.assertEqual(result.returncode, 0)
        self.assertEqual(stops(), 2)
        self.assertEqual(self.running.read_text(), OLD)
        self.assertIn("daemon stays on 0.2.2",
                      (self.home / "Library/Logs/ocean-update.log").read_text())
        # A run by hand tries it again, and a schedule tries a newer version.
        result = self.update()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(stops(), 4)
        newer = "4" * 40
        (self.package / "package.json").write_text(json.dumps(
            {"name": "@kingmaker-systems/ocean", "oceanRevision": newer, "version": "0.2.4"}
        ))
        result = self.update("--auto", latest="0.2.4", guard=["active"])
        self.assertEqual(result.returncode, 0)
        self.assertEqual(self.running.read_text(), newer)

    def test_scheduled_runs_try_a_rejected_revision_again_after_a_day(self):
        self.supervise()
        # A busy computer can make a good guard look like a broken one.
        self.assertEqual(self.update("--auto", manager="launchd", guard=["starting"]).returncode, 1)
        mark = self.home / ".local/state/ocean/update-guard-rejected"
        for hours, running in ((23, OLD), (25, NEW)):
            with self.subTest(hours=hours):
                made = time.time() - hours * 3600
                os.utime(mark, (made, made))
                result = self.update("--auto", guard=["active"])
                self.assertEqual(result.returncode, 0)
                self.assertEqual(self.running.read_text(), running)

    def test_starting_delete_guard_is_waited_for(self):
        current = self.supervise()
        result = self.update(manager="launchd", guard=["starting"] * 3 + ["active"])
        self.assertEqual((result.returncode, result.stdout.strip()),
                         (0, "updated daemon 0.2.2 → 0.2.3"))
        self.assertEqual(current.resolve().name, f"ocean-daemon-{NEW}")

    def test_broken_delete_guard_is_reported_without_a_supervisor(self):
        result = self.update(guard=["broken"])
        self.assertEqual((result.returncode, result.stdout.strip()),
                         (1, "daemon update failed; the new revision's delete guard does not work"))

    def test_broken_delete_guard_on_the_current_version_does_not_restart(self):
        self.running.write_text(NEW)
        result = self.update(guard=["broken"])
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "already current"))
        self.assertIsNone(self.old_process.poll())

    def test_systemd_restarts_only_named_user_unit_and_rolls_back(self):
        current = self.supervise()
        result = self.update(manager="systemd", fail=True)
        self.assertEqual((result.returncode, result.stdout.strip()),
                         (1, "daemon update failed; rolled back to 0.2.2"))
        self.assertEqual(os.readlink(current), f"ocean-daemon-{OLD}")
        self.assertEqual(self.running.read_text(), OLD)
        self.assertEqual([args for args in self.calls("systemctl") if "restart" in args],
                         [["--user", "restart", "ocean-daemon.service"]] * 2)
        self.assertIsNone(self.old_process.poll())

    def test_systemd_promotes_release(self):
        current = self.supervise()
        result = self.update(manager="systemd")
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "updated daemon 0.2.2 → 0.2.3"))
        self.assertEqual(current.resolve().name, f"ocean-daemon-{NEW}")
        self.assertEqual(current.read_bytes(), self.binary.read_bytes())
        self.assertIsNone(self.old_process.poll())

    def test_same_revision_skips_process_and_activity_probes(self):
        self.running.write_text(NEW)
        result = self.update()
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "already current"))
        self.assertEqual(self.calls("lsof"), [])
        self.assertIsNone(self.old_process.poll())

    def test_ambiguous_listener_is_untouched(self):
        result = self.update(ambiguous=True)
        self.assertEqual(result.returncode, 0)
        self.assertIn("could not identify a single owned listener", result.stdout)
        self.assertIsNone(self.old_process.poll())

    def test_missing_helper_installs_package_without_probing_daemon(self):
        self.helper.unlink()
        result = self.update()
        self.assertEqual(result.returncode, 0)
        self.assertIn("could not restart daemon (shared helper unavailable)", result.stdout)
        self.assertEqual(self.calls("npm"), [["install", "-g", "@kingmaker-systems/ocean@latest"],
                                            ["root", "-g"]])
        self.assertEqual(self.calls("curl"), [])
        self.assertIsNone(self.old_process.poll())

    def test_invalid_helper_installs_without_probing_daemon(self):
        self.helper.write_text("return 69\n")
        result = self.update()
        self.assertEqual(result.returncode, 0)
        self.assertIn("could not restart daemon (shared helper unavailable)", result.stdout)
        self.assertEqual(self.calls("npm"), [["install", "-g", "@kingmaker-systems/ocean@latest"],
                                            ["root", "-g"]])
        self.assertEqual(self.calls("curl"), [])
        self.assertIsNone(self.old_process.poll())

    def test_bun_prefers_global_bin_over_invoking_package(self):
        stale = self.home / "stale"
        stale.mkdir()
        shutil.copy2(self.helper, stale / self.helper.name)
        self.script = Path(shutil.copy2(self.script, stale / self.script.name))
        global_bin = self.home / "global-bin"
        global_bin.mkdir()
        (global_bin / "ocean-update").symlink_to(self.package / self.script.name)
        shutil.copy2(self.mocks / "npm", self.mocks / "bun")
        self.running.write_text(NEW)
        result = self.update()
        self.assertEqual((result.returncode, result.stdout.strip()), (0, "already current"))
        self.assertEqual(self.calls("bun"), [["add", "-g", "@kingmaker-systems/ocean@latest"],
                                           ["pm", "bin", "-g"]])
        self.assertEqual(self.calls("npm"), [])


if __name__ == "__main__":
    unittest.main()
