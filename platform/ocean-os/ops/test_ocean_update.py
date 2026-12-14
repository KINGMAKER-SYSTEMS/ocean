#!/usr/bin/env python3
"""Test package updates with disposable processes and fixture-only supervisors."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest

PACKAGE = Path(__file__).resolve().parents[1] / "packaging/npm"
OLD = "2" * 40
NEW = "1" * 40
LABEL = "dev.risingtides.ocean-daemon"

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
with (home / "calls").open("a") as trace:
    trace.write(json.dumps([name, *args]) + "\n")

def restart():
    assert (current.parent / ".install-lock").is_dir()
    running.write_text("3" * 40 if selected.startswith("1") and state["fail"] else selected)

if name == "npm":
    if args == ["root", "-g"]:
        print(home / "global")
    else:
        assert args == ["install", "-g", "@kingmaker-systems/ocean@latest"]
elif name == "bun":
    if args == ["pm", "bin", "-g"]:
        print(home / "global-bin")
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
    if args == ["print", job]:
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
    assert state["manager"] == "systemd" and args[-1] == "ocean-daemon.service"
    if args[:-1] == ["--user", "show", "-p", "MainPID", "--value"]:
        print(pid)
    elif args[:-1] == ["--user", "show", "-p", "LoadState", "--value"]:
        print("loaded")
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
        for name in ("awk", "bash", "cmp", "dirname", "grep", "id", "install", "ln",
                     "mkdir", "mktemp", "ps", "python3", "rm", "rmdir", "sleep", "sort"):
            (mocks / name).symlink_to(shutil.which(name))
        timeout = mocks / "timeout"
        timeout.write_text('#!/bin/sh\nshift\nexec "$@"\n')
        timeout.chmod(0o755)
        self.mocks = mocks
        self.env = {"PATH": str(mocks), "HOME": str(self.home), "OCEAN_UPDATE_IDLE_MAX_WAIT": "3",
                    "OCEAN_UPDATE_HEALTH_TIMEOUT": "2"}
        self.settings = {"manager": "", "pid": self.old_process.pid, "busy": False,
                         "fail": False, "ambiguous": False, "legacy": False, "unlinked": False,
                         "busy_on_recheck": False}

    def stop_fixture(self):
        if self.old_process.poll() is None:
            self.old_process.terminate()
        self.reaper.join(timeout=5)

    def update(self, **settings):
        self.settings.update(settings)
        (self.home / "config").write_text(json.dumps(self.settings))
        return subprocess.run(["/bin/bash", str(self.script)], env=self.env,
                              capture_output=True, text=True, timeout=15)

    def calls(self, tool):
        return [call[1:] for call in map(json.loads, (self.home / "calls").read_text().splitlines())
                if call[0] == tool]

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
        self.assertEqual(self.calls("npm"), [["install", "-g", "@kingmaker-systems/ocean@latest"]])
        self.assertEqual(self.calls("curl"), [])
        self.assertIsNone(self.old_process.poll())

    def test_invalid_helper_installs_without_probing_daemon(self):
        self.helper.write_text("return 69\n")
        result = self.update()
        self.assertEqual(result.returncode, 0)
        self.assertIn("could not restart daemon (shared helper unavailable)", result.stdout)
        self.assertEqual(self.calls("npm"), [["install", "-g", "@kingmaker-systems/ocean@latest"]])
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
