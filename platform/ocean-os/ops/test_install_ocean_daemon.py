#!/usr/bin/env python3
"""Non-live installer fixtures: redirect only the copied script's HOME token.

The process HOME is preserved. All service/build/network commands resolve to
fixture executables; file operations remain real inside one temporary directory.
"""
import json
import os
from pathlib import Path
import pty
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

SOURCE = Path(__file__).with_name("install-ocean-daemon.sh")
NEW_SHA = "1" * 40
NEW_REV = NEW_SHA[:12]
OLD_REV = "2" * 12
HELPER = SOURCE.parent.parent / "packaging/npm/ocean-daemon-update-common.sh"
LABEL = "dev.risingtides.ocean-daemon"
UPDATE_LABEL = "dev.risingtides.ocean-daemon-update"

MOCK = r"""
import hashlib, json, os, pathlib, subprocess, sys
root = pathlib.Path(os.environ["OCEAN_INSTALL_FIXTURE_HOME"])
state_path = root / "state.json"
state = json.loads(state_path.read_text())
args = sys.argv[1:]
name = pathlib.Path(sys.argv[0]).name
state["calls"].append([name] + args)
scenario = state["scenario"]
new = state.get("running_rev") == "1" * 12
current = root / ".local/libexec/ocean-daemon/current"
selected_new = current.is_symlink() and pathlib.Path(os.readlink(current)).name == "ocean-daemon-" + "1" * 40
def save():
    state_path.write_text(json.dumps(state))
def end(code=0, value=None):
    save()
    if value is not None:
        print(value)
    sys.exit(code)
if name == "git":
    command = args[2:]
    if command[0] == "fetch":
        end(12 if scenario == "fetch_failure" else 0)
    if command[0] == "status":
        if scenario == "status_failure" or (scenario == "postbuild_status_failure" and state.get("built")):
            end(128)
        dirty = scenario == "dirty" or (scenario == "postbuild_dirty" and state.get("built"))
        end(value=" M Cargo.lock" if dirty else "")
    if command[0] == "rev-parse":
        value = "1" * (12 if "--short=12" in command else 40)
        if command[-1] == "origin/main" and scenario == "old_main":
            value = "3" * 40
        if command[-1] == "HEAD" and scenario == "changed_head" and state.get("built"):
            value = "3" * 40
        end(value=value)
    if command[0] == "hash-object":
        end(value=hashlib.sha1(pathlib.Path(command[-1]).read_bytes()).hexdigest())
    if command[0] == "cat-file":
        known = b"# older updater script\n", (pathlib.Path(args[1]) / "ops/update-ocean-daemon.sh").read_bytes()
        end(command[-1] not in [hashlib.sha1(version).hexdigest() for version in known])
    end(98)
elif name == "cargo":
    if scenario == "build_failure":
        end(101)
    state["built"] = True
    target = pathlib.Path(args[args.index("--target-dir") + 1]) / "release/ocean-daemon"
    target.parent.mkdir(parents=True, exist_ok=True)
    app = b"# app\n" if "OCEAN_WEB_BUNDLE" in os.environ else b""
    target.write_bytes(b"#!/bin/sh\necho ocean-daemon 111111111111\n" + app)
    target.chmod(0o755)
    end()
elif name == "launchctl":
    action = args[0]
    if action == "print-disabled":
        if scenario == "disabled_inspection_failure":
            end(17)
        if scenario == "malformed_disabled":
            end(value='disabled services = {\n "dev.risingtides.ocean-daemon" => trueXYZ\n}')
        if state.get("modern_spelling", False):
            disabled = "disabled" if state.get("disabled", False) else "enabled"
        else:
            disabled = "true" if state.get("disabled", False) else "false"
        end(value='disabled services = {\n "dev.risingtides.ocean-daemon" => ' + disabled + '\n}')
    update = args[-1].endswith(("ocean-daemon-update", "ocean-daemon-update.plist"))
    loaded = "update_loaded" if update else "loaded"
    pending = loaded + "_pending"
    if action == "print":
        if state.get(pending):
            if scenario == "unknown_unload":
                end(5)
            state[pending] -= 1
            if not state[pending]:
                state[loaded] = False
                if not update:
                    state["running_rev"] = None
        end(0 if state.get(loaded, False) else 113)
    if action == "bootout":
        if state.get(loaded):
            state[pending] = (1000 if scenario in ("unload_timeout", "unknown_unload")
                              else 62 if scenario == "unload_failure" and not state.get(pending)
                              else 3)
        end()
    if action == "bootstrap":
        # Every attempt, even a failed one, must immediately follow proven absence.
        if (state.get(loaded) or state.get(pending) or
                state["calls"][-2][1:2] != ["print"]):
            state["unsafe_bootstrap"] = True
            end(99)
        key = loaded + "_bootstraps"
        state[key] = state.get(key, 0) + 1
        if scenario == "transient_bootstrap" and state[key] == 1:
            end(9)
        if update:
            if selected_new and scenario == "update_bootstrap_failure":
                end(9)
            state[loaded] = True
            end()
        if selected_new and scenario == "bootstrap_failure":
            end(9)
        if not selected_new and scenario == "rollback_failure":
            end(24)
        state[loaded] = True
        state["running_rev"] = ("1" if selected_new else "2") * 12
        end()
    if action == "enable":
        state["disabled"] = False
        end()
    if action == "disable":
        state["disabled"] = True
        end()
    if action == "kickstart":
        if not state["loaded"]:
            end(6)
        state["running_rev"] = ("1" if selected_new else "2") * 12
        end()
    end(97)
elif name == "curl":
    if not state["loaded"]:
        end(22)
    endpoint = args[-1].rsplit("/", 1)[-1]
    if endpoint == "metrics":
        if scenario == "missing_gauge":
            end(value="another_metric 0")
        end(value="ocean_turns_in_flight " + ("1" if scenario == "active_turn" else "0"))
    if endpoint == "requests":
        pending = scenario[len("request_"):] if scenario.startswith("request_") else None
        end(value=json.dumps({"ok": True, "requests": [{"state": pending}] if pending else []}))
    if new and scenario == "health_failure" and endpoint == "health":
        end(22)
    rev = state["running_rev"]
    if new and ((scenario == "stale_health" and endpoint == "health") or
                (scenario == "stale_ready" and endpoint == "ready")):
        rev = "2" * 12
    ok = not (new and endpoint == "ready" and scenario in ("not_ready", "rollback_failure"))
    body = {"ok": ok, "rev": rev}
    if new and endpoint == "ready" and scenario == "login_at_its_limit":
        body.update(ok=False, unready_reason="quota_exhausted", ready_again_at=1_900_000_000)
    end(value=json.dumps(body))
elif name == "plutil":
    end(17 if scenario == "plist_failure" else 0)
elif name == "sleep":
    end()
elif name == "mv":
    if scenario == "publication_failure" and args[-1].endswith("/launch.sh") and not state.get("publication_failed"):
        state["publication_failed"] = True
        end(31)
    save()
    sys.exit(subprocess.call(["/bin/mv"] + args))
end(96)
"""


class InstallerFixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ocean-daemon-install-")
        self.root = Path(self.temp.name)
        self.fixture_home = self.root / "operator & home"
        self.fixture_home.mkdir()
        self.repo = self.root / "repo" / "platform" / "ocean-os"
        (self.repo / "ops").mkdir(parents=True)
        (self.repo / "deploy").mkdir()
        source = SOURCE.read_text()
        source = re.sub(r"(?<=\$)HOME\b|(?<=\$\{)HOME\b", "OCEAN_INSTALL_FIXTURE_HOME", source)
        self.script = self.repo / "ops/install-ocean-daemon.sh"
        self.script.write_text(source)
        (self.repo / "deploy/ocean-daemon.sh").write_text("#!/bin/sh\n# candidate launcher\n")
        (self.repo / f"deploy/{LABEL}.plist").write_text("<plist>__OCEAN_HOME__</plist>\n")
        # #631: the installer also renders + loads the updater agent, so the
        # fixture repo must ship both templates and the updater script.
        (self.repo / f"deploy/{UPDATE_LABEL}.plist").write_text(
            "<plist>__OCEAN_HOME__ update</plist>\n")
        (self.repo / "ops/update-ocean-daemon.sh").write_text(
            "#!/bin/sh\n# candidate updater script\n")
        self.helper = self.repo / "packaging/npm/ocean-daemon-update-common.sh"
        self.helper.parent.mkdir(parents=True)
        self.helper.write_bytes(HELPER.read_bytes())
        self.libexec = self.fixture_home / ".local/libexec/ocean-daemon"
        self.libexec.mkdir(parents=True)
        self.old_binary = self.libexec / f"ocean-daemon-{OLD_REV}"
        self.old_binary.write_bytes(b"known working binary\n")
        self.old_binary.chmod(0o755)
        self.current = self.libexec / "current"
        # Relative old target proves rollback preserves the exact symlink bytes.
        self.current.symlink_to(self.old_binary.name)
        self.launcher = self.libexec / "launch.sh"
        self.launcher.write_bytes(b"known working launcher\n")
        self.launcher.chmod(0o751)
        self.plist = self.fixture_home / f"Library/LaunchAgents/{LABEL}.plist"
        self.plist.parent.mkdir(parents=True)
        self.plist.write_bytes(b"known working plist\n")
        self.plist.chmod(0o640)
        self.command = self.fixture_home / ".local/bin/ocean-daemon"
        self.command.parent.mkdir(parents=True)
        self.command.symlink_to("../../libexec/ocean-daemon/current")
        self.state_file = self.fixture_home / "state.json"
        self.state = {"scenario": "success", "loaded": True, "running_rev": OLD_REV, "calls": []}
        mocks = self.fixture_home / ".cargo/bin"
        mocks.mkdir(parents=True)
        for name in ("git", "cargo", "launchctl", "curl", "plutil", "sleep", "mv"):
            path = mocks / name
            path.write_text(f"#!{sys.executable}\n" + MOCK)
            path.chmod(0o755)
        self.baseline = self.snapshot()

    def tearDown(self):
        self.temp.cleanup()

    def snapshot(self):
        result = {}
        for path in (self.current, self.launcher, self.plist, self.command, self.old_binary):
            if path.is_symlink():
                result[str(path)] = ("link", os.readlink(path))
            elif path.exists():
                result[str(path)] = ("file", path.read_bytes(), stat.S_IMODE(path.stat().st_mode))
            else:
                result[str(path)] = None
        return result

    def prepare(self, scenario="success"):
        self.state["scenario"] = scenario
        self.state_file.write_text(json.dumps(self.state))
        env = dict(os.environ)
        env["OCEAN_INSTALL_FIXTURE_HOME"] = str(self.fixture_home)
        env["CARGO_TARGET_DIR"] = str(self.root / "wrong inherited target")
        return env

    def write_web_build(self, commands):
        script = self.repo / "packaging/build-web-bundle.sh"
        script.write_text(f"#!/bin/bash\n{commands}\n")
        script.chmod(0o755)

    def assert_ends(self, pid):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            time.sleep(0.05)
        self.fail(f"process {pid} still runs")

    def run_install(self, scenario="success"):
        env = self.prepare(scenario)
        completed = subprocess.run(["bash", str(self.script)], env=env, capture_output=True,
                                   text=True, timeout=20)
        self.state = json.loads(self.state_file.read_text())
        self.last_output = completed.stdout + completed.stderr
        self.assertFalse((self.libexec / ".install-lock").exists())
        self.assertFalse(self.state.get("unsafe_bootstrap"))
        self.assertFalse(any(call[:2] == ["launchctl", "kickstart"]
                             for call in self.state["calls"]))
        return completed

    def assert_restored(self, completed, expected_status, recovered=True):
        self.assertEqual(completed.returncode, expected_status, completed.stdout + completed.stderr)
        self.assertEqual(self.snapshot(), self.baseline)
        self.assertEqual(self.state["loaded"], recovered)
        if recovered:
            self.assertEqual(self.state["running_rev"], OLD_REV)
            if self.state.get("loaded_bootstraps"):
                self.assertEqual([call[-1].rsplit("/", 1)[-1] for call in self.state["calls"]
                                  if call[0] == "curl"][-2:], ["health", "ready"])

    def test_success_uses_locked_real_configuration_and_keeps_recovery_artifact(self):
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(os.readlink(self.current), str(self.libexec / f"ocean-daemon-{NEW_SHA}"))
        self.assertEqual(self.old_binary.read_bytes(), b"known working binary\n")
        self.assertEqual(self.state["running_rev"], NEW_REV)
        self.assertEqual(self.state["loaded_bootstraps"], 1)
        self.assertEqual(self.state["update_loaded_bootstraps"], 1)
        deployed_helper = self.libexec / "update" / self.helper.name
        self.assertEqual(deployed_helper.read_bytes(), self.helper.read_bytes())
        cargo = next(call for call in self.state["calls"] if call[0] == "cargo")
        self.assertEqual(cargo[1:], ["build", "--locked", "-p", "ocean-daemon", "--release",
                                  "--features", "legacy-chromium", "--target-dir", str(self.repo / "target")])
        self.assertEqual(self.plist.read_text(), f"<plist>{self.fixture_home}</plist>\n")

    def test_the_web_app_goes_into_the_daemon_if_it_can_be_built(self):
        installed = self.libexec / f"ocean-daemon-{NEW_SHA}"
        for commands, app in (("exit 3", False), ('mkdir "$1"; exit 1', False), ('mkdir "$1"', True)):
            with self.subTest(commands=commands):
                self.write_web_build(commands)
                installed.unlink(missing_ok=True)
                self.state = {"loaded": True, "running_rev": OLD_REV, "calls": []}
                result = self.run_install()
                self.assertEqual(result.returncode, 0, self.last_output)
                self.assertEqual(b"# app" in installed.read_bytes(), app)
                self.assertEqual("building the daemon without the web app" in self.last_output, not app)
                self.assertEqual(list(self.libexec.glob(".install.*")), [])

    def test_installing_a_commit_again_adds_the_web_app_and_never_loses_it(self):
        installed = self.libexec / f"ocean-daemon-{NEW_SHA}"
        for commands, app, kept in (("exit 3", False, False), ('mkdir "$1"', True, False),
                                    ("exit 3", True, True), ('mkdir "$1"', True, False)):
            with self.subTest(commands=commands, app=app):
                self.write_web_build(commands)
                result = self.run_install()
                self.assertEqual(result.returncode, 0, self.last_output)
                self.assertEqual(b"# app" in installed.read_bytes(), app)
                self.assertEqual("keeping the program of this commit" in self.last_output, kept)
                self.assertEqual(os.readlink(self.current), str(installed))
                self.assertEqual(self.state["running_rev"], NEW_REV)

    def test_a_failed_install_brings_the_program_of_the_same_commit_back(self):
        installed = self.libexec / f"ocean-daemon-{NEW_SHA}"
        self.write_web_build("exit 3")
        self.assertEqual(self.run_install().returncode, 0, self.last_output)
        before = installed.read_bytes()
        self.write_web_build('mkdir "$1"')
        self.assertEqual(self.run_install("publication_failure").returncode, 31, self.last_output)
        self.assertIn("previous installation restored", self.last_output)
        self.assertEqual(installed.read_bytes(), before)
        self.assertEqual(os.readlink(self.current), str(installed))
        self.assertTrue(self.state["loaded"])

    def test_a_hangup_does_not_reach_the_web_build_under_nohup(self):
        # The program that waits for the web build is the parent of this script.
        self.write_web_build('kill -HUP $PPID; sleep 0.5; mkdir "$1"')
        env = self.prepare()
        completed = subprocess.run(["bash", str(self.script)], env=env, capture_output=True, text=True, timeout=20,
                                   preexec_fn=lambda: signal.signal(signal.SIGHUP, signal.SIG_IGN))
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertIn(b"# app", (self.libexec / f"ocean-daemon-{NEW_SHA}").read_bytes())

    def test_ctrl_c_ends_the_web_build_and_the_installation(self):
        self.write_web_build('/bin/sleep 60 & echo "building $!."; wait')
        env = self.prepare()
        installer, terminal = pty.fork()
        if installer == 0:
            os.execve("/bin/bash", ["bash", str(self.script)], env)
        shown = b""
        pressed = False
        while True:
            try:
                read = os.read(terminal, 4096)
            except OSError: # Linux says so when the other end is closed
                break
            if not read:
                break
            shown += read
            if not pressed and re.search(rb"building \d+\.", shown):
                os.write(terminal, b"\x03")
                pressed = True
        os.close(terminal)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(installer, 0)[1]), 130, shown)
        self.assert_ends(int(re.search(rb"building (\d+)\.", shown)[1]))
        self.assertFalse(any(call[0] == "cargo"
                             for call in json.loads(self.state_file.read_text())["calls"]))
        self.assertEqual(self.snapshot(), self.baseline)

    def test_the_limit_ends_the_web_build_with_everything_it_started(self):
        script = f'source "{HELPER}"; bounded 1 bash -c \'/bin/sleep 60 & echo $!; wait\''
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, 124, result.stderr)
        self.assert_ends(int(result.stdout))

    def test_prepublication_failures_leave_prior_installation_untouched(self):
        for scenario, code in (("fetch_failure", 12), ("old_main", 64), ("dirty", 64),
                               ("build_failure", 101), ("postbuild_dirty", 64),
                               ("status_failure", 128), ("postbuild_status_failure", 128),
                               ("changed_head", 64), ("plist_failure", 17),
                               ("disabled_inspection_failure", 17), ("malformed_disabled", 70),
                               ("active_turn", 75), ("missing_gauge", 75), ("request_queued", 75),
                               ("request_waiting_for_permission", 75), ("request_cancelling", 75)):
            with self.subTest(scenario=scenario):
                self.state = {"loaded": True, "running_rev": OLD_REV, "calls": []}
                self.assert_restored(self.run_install(scenario), code)
                self.assertFalse(any(call[0] == "launchctl" and call[1] == "bootout"
                                     for call in self.state["calls"]))

    def test_immutable_collision_never_overwrites_artifact(self):
        destination = self.libexec / f"ocean-daemon-{NEW_SHA}"
        destination.write_bytes(b"different existing revision artifact")
        destination.chmod(0o755)
        self.assert_restored(self.run_install(), 65)
        self.assertEqual(destination.read_bytes(), b"different existing revision artifact")

    def test_reinstall_reuses_identical_artifact(self):
        destination = self.libexec / f"ocean-daemon-{NEW_SHA}"
        destination.write_bytes(b"#!/bin/sh\necho ocean-daemon 111111111111\n")
        destination.chmod(0o755)
        inode = destination.stat().st_ino
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(destination.stat().st_ino, inode)

    def test_replaces_every_updater_version_the_repository_knows_but_no_local_change(self):
        script = self.libexec / "update/update-ocean-daemon.sh"
        script.parent.mkdir()
        script.write_text("# changed by hand\n")
        self.assert_restored(self.run_install(), 65)
        self.assertEqual(script.read_text(), "# changed by hand\n")
        script.write_text("# older updater script\n")
        self.assertEqual(self.run_install().returncode, 0, self.last_output)
        self.assertEqual(script.read_bytes(), (self.repo / "ops/update-ocean-daemon.sh").read_bytes())

    def test_failed_partial_publication_restores_files_and_prior_job(self):
        self.assert_restored(self.run_install("publication_failure"), 31)
        self.assertEqual(self.state["loaded_bootstraps"], 1)

    def test_failed_restart_and_readiness_restore_prior_tuple_and_job(self):
        for scenario, code in (("unload_failure", 75), ("bootstrap_failure", 70),
                               ("health_failure", 70), ("stale_health", 70),
                               ("stale_ready", 70), ("not_ready", 70)):
            with self.subTest(scenario=scenario):
                self.state = {"loaded": True, "running_rev": OLD_REV, "calls": []}
                self.assert_restored(self.run_install(scenario), code)
                self.assertIn("previous installation restored", self.last_output)

    def test_a_login_at_its_limit_does_not_fail_the_install(self):
        self.assertEqual(self.run_install("login_at_its_limit").returncode, 0, self.last_output)

    def test_transient_bootstrap_retries_for_both_jobs(self):
        result = self.run_install("transient_bootstrap")
        self.assertEqual(result.returncode, 0, self.last_output)
        self.assertEqual(self.state["loaded_bootstraps"], 2)
        self.assertEqual(self.state["update_loaded_bootstraps"], 2)

    def test_unproven_unload_never_bootstraps_and_retains_backup(self):
        for scenario in ("unknown_unload", "unload_timeout"):
            with self.subTest(scenario=scenario):
                self.state = {"loaded": True, "running_rev": OLD_REV, "calls": []}
                self.assert_restored(self.run_install(scenario), 75)
                self.assertNotIn("loaded_bootstraps", self.state)
                self.assertIn("rollback could not prove recovery", self.last_output)

    def test_updater_failure_rolls_back_both_jobs(self):
        script = self.libexec / "update/update-ocean-daemon.sh"
        script.parent.mkdir()
        script.write_bytes((self.repo / "ops/update-ocean-daemon.sh").read_bytes())
        plist = self.plist.with_name(f"{UPDATE_LABEL}.plist")
        plist.write_bytes(b"previous updater plist")
        helper = script.with_name(self.helper.name)
        helper.write_bytes(b"# previous updater helper\n")
        self.state["update_loaded"] = True
        self.assert_restored(self.run_install("update_bootstrap_failure"), 70)
        self.assertTrue(self.state["update_loaded"])
        self.assertEqual(plist.read_bytes(), b"previous updater plist")
        self.assertEqual(helper.read_bytes(), b"# previous updater helper\n")
        self.assertEqual(script.read_bytes(), (self.repo / "ops/update-ocean-daemon.sh").read_bytes())
        self.assertEqual(self.state["update_loaded_bootstraps"], 12)
        self.assertIn("previous installation restored", self.last_output)

    def test_rollback_failure_retains_private_backup_and_original_status(self):
        result = self.run_install("rollback_failure")
        self.assert_restored(result, 70, recovered=False)
        self.assertIn("rollback could not prove recovery", result.stderr)
        self.assertEqual(self.state["loaded_bootstraps"], 12)
        stages = list(self.libexec.glob(".install.*"))
        self.assertEqual(len(stages), 1)
        self.assertEqual(stat.S_IMODE(stages[0].stat().st_mode), 0o700)
        self.assertEqual((stages[0] / "previous-launcher").read_bytes(), self.launcher.read_bytes())

    def test_first_install_failure_removes_partial_selection_and_stays_unloaded(self):
        for path in (self.current, self.launcher, self.plist, self.command, self.old_binary):
            path.unlink()
        self.state = {"loaded": False, "running_rev": None, "calls": []}
        self.baseline = self.snapshot()
        self.assert_restored(self.run_install("not_ready"), 70, recovered=False)

    def test_first_install_success_bootstraps_the_new_release(self):
        for path in (self.current, self.launcher, self.plist, self.command, self.old_binary):
            path.unlink()
        self.state = {"loaded": False, "running_rev": None, "calls": []}
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.state["loaded"])
        self.assertEqual(self.state["running_rev"], NEW_REV)

    def test_failed_install_preserves_disabled_override_and_prior_loaded_state(self):
        self.state["disabled"] = True
        self.assert_restored(self.run_install("not_ready"), 75)
        self.assertTrue(self.state["disabled"])
        self.assertFalse(any(call[0] == "launchctl" and call[1] != "print-disabled"
                             for call in self.state["calls"]))

    def test_disabled_first_install_failure_restores_override_without_loading_job(self):
        for path in (self.current, self.launcher, self.plist, self.command, self.old_binary):
            path.unlink()
        self.state = {"loaded": False, "disabled": True, "running_rev": None, "calls": []}
        self.baseline = self.snapshot()
        self.assert_restored(self.run_install("not_ready"), 75, recovered=False)
        self.assertTrue(self.state["disabled"])
        self.assertFalse(any(call[0] == "launchctl" and call[1] != "print-disabled"
                             for call in self.state["calls"]))

    def test_modern_enabled_spelling_installs(self):
        # macOS 26 launchctl prints overrides as enabled/disabled, not true/false.
        self.state["modern_spelling"] = True
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.state["running_rev"], NEW_REV)

    def test_modern_disabled_spelling_preserves_override(self):
        self.state["modern_spelling"] = True
        self.state["disabled"] = True
        self.assert_restored(self.run_install("not_ready"), 75)
        self.assertTrue(self.state["disabled"])
        self.assertFalse(any(call[0] == "launchctl" and call[1] != "print-disabled"
                             for call in self.state["calls"]))

    def test_cleanup_keeps_prior_relative_target_even_outside_newest_three(self):
        os.utime(self.old_binary, (1, 1))
        for number in range(4):
            artifact = self.libexec / f"ocean-daemon-retained-{number}"
            artifact.write_bytes(b"older staged artifact")
            os.utime(artifact, (number + 2, number + 2))
        result = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.old_binary.exists())


class ToolchainPinContract(unittest.TestCase):
    """PATH values must keep rustup's proxies so rust-toolchain.toml is honored.

    A direct ~/.rustup/toolchains/<name>/bin directory holds the real
    cargo/rustc, so prepending it silently overrides the pinned channel.
    """

    OPERATIONS = SOURCE.parent
    DEPLOY = OPERATIONS.parent / "deploy"
    # (path, expected leading PATH entry). Entries are matched as prefixes
    # because `${HOME:-}` itself contains a colon.
    CONTRACTS = (
        (OPERATIONS / "install-ocean-daemon.sh", "$HOME/.cargo/bin:"),
        (OPERATIONS / "install-ocean-tui.sh", "$HOME/.cargo/bin:"),
        (DEPLOY / "ocean-daemon.sh", "${HOME:-}/.cargo/bin:"),
        (DEPLOY / f"{LABEL}.plist", "__OCEAN_HOME__/.cargo/bin:"),
    )

    def test_path_entries_never_bypass_the_rust_toolchain_pin(self):
        for path, first in self.CONTRACTS:
            with self.subTest(path=path.name):
                text = path.read_text()
                self.assertNotIn(".rustup/toolchains/", text,
                                 f"{path.name} must not prepend a direct toolchain directory")
                if path.suffix == ".plist":
                    match = re.search(r"<key>PATH</key>\s*<string>([^<]+)</string>", text)
                else:
                    match = re.search(r'^export PATH="([^"]+)"', text, re.M)
                    self.assertTrue(match.group(1).endswith(":$PATH"),
                                    f"{path.name} must preserve the inherited PATH")
                self.assertIsNotNone(match, f"{path.name} must define a PATH")
                self.assertTrue(match.group(1).startswith(first),
                                f"{path.name} must prefer rustup's proxies: {match.group(1)}")


class LauncherEnvFileContract(unittest.TestCase):
    """deploy/ocean-daemon.sh reads federation.env and mesh.env as data: only
    their allowlisted keys, never over a value the plist or caller already set,
    and never from a file another user could write."""

    LAUNCHER = SOURCE.parent.parent / "deploy" / "ocean-daemon.sh"
    PEERS = "studio=http://100.64.0.1:11434/v1"

    def launch(self, files, env=None):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            config = home / ".config/ocean-rs"
            config.mkdir(parents=True)
            for name, (text, mode) in files.items():
                path = config / name
                path.write_text(text)
                path.chmod(mode)
            binary = home / "fake-daemon"
            binary.write_text("#!/bin/sh\n"
                              "printf 'peers=%s\\n' \"${OCEAN_MESH_PEERS-<unset>}\"\n"
                              "printf 'federation=%s\\n' \"${OCEAN_FEDERATION_URL-<unset>}\"\n"
                              "printf 'hub_url=%s\\n' \"${OCEAN_LOGIN_HUB_URL-<unset>}\"\n"
                              "printf 'hub_key=%s\\n' \"${OCEAN_LOGIN_HUB_KEY-<unset>}\"\n"
                              "printf 'bind=%s\\n' \"${OCEAN_BIND-<unset>}\"\n"
                              "printf 'hosts=%s\\n' \"${OCEAN_ALLOWED_HOSTS-<unset>}\"\n"
                              "printf 'other=%s\\n' \"${OCEAN_YOLO_EXTRA-<unset>}\"\n")
            binary.chmod(0o755)
            run_env = {"HOME": str(home), "PATH": "/usr/bin:/bin",
                       "OCEAN_DAEMON_BIN": str(binary)}
            run_env.update(env or {})
            result = subprocess.run(["bash", str(self.LAUNCHER)], env=run_env,
                                    capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        values = dict(line.split("=", 1) for line in result.stdout.splitlines()
                      if "=" in line and not line.startswith("==>"))
        return values, result.stderr

    def test_mesh_env_supplies_the_peers(self):
        values, _ = self.launch({"mesh.env": (f"# peers\nOCEAN_MESH_PEERS={self.PEERS}\n", 0o600)})
        self.assertEqual(values["peers"], self.PEERS)

    def test_mesh_env_says_where_a_login_hub_listens(self):
        values, _ = self.launch({"mesh.env": ("OCEAN_BIND=127.0.0.1:4780,192.0.2.1:4780\n"
                                              "OCEAN_ALLOWED_HOSTS=mini.invalid\n", 0o600)})
        self.assertEqual(values["bind"], "127.0.0.1:4780,192.0.2.1:4780")
        self.assertEqual(values["hosts"], "mini.invalid")

    def test_a_value_already_set_wins_over_the_file(self):
        values, _ = self.launch({"mesh.env": (f"OCEAN_MESH_PEERS={self.PEERS}\n", 0o600)},
                                env={"OCEAN_MESH_PEERS": "air=http://100.64.0.2:11434/v1"})
        self.assertEqual(values["peers"], "air=http://100.64.0.2:11434/v1")

    def test_mesh_env_supplies_login_hub_keys_and_already_set_values_win(self):
        files = {"mesh.env": ("OCEAN_LOGIN_HUB_URL=http://mini.invalid:4780\n"
                              "OCEAN_LOGIN_HUB_KEY=fixture-file-key\n", 0o600)}
        for env in ({}, {"OCEAN_LOGIN_HUB_URL": "http://other.invalid:4780",
                         "OCEAN_LOGIN_HUB_KEY": "fixture-caller-key"},
                    {"OCEAN_LOGIN_HUB_URL": "", "OCEAN_LOGIN_HUB_KEY": ""}):
            with self.subTest(env=env):
                values, _ = self.launch(files, env=env)
                self.assertEqual(values["hub_url"], env.get(
                    "OCEAN_LOGIN_HUB_URL", "http://mini.invalid:4780"))
                self.assertEqual(values["hub_key"], env.get(
                    "OCEAN_LOGIN_HUB_KEY", "fixture-file-key"))

    def test_hub_key_needs_an_owner_only_mesh_env(self):
        body = (f"OCEAN_MESH_PEERS={self.PEERS}\n"
                "OCEAN_LOGIN_HUB_URL=http://mini.invalid:4780\n"
                "OCEAN_LOGIN_HUB_KEY=fixture-key\n")
        for mode in (0o644, 0o640, 0o604):
            with self.subTest(mode=oct(mode)):
                values, stderr = self.launch({"mesh.env": (body, mode)})
                self.assertEqual(values["peers"], self.PEERS)
                self.assertEqual(values["hub_url"], "http://mini.invalid:4780")
                self.assertEqual(values["hub_key"], "<unset>")
                self.assertIn("skipped OCEAN_LOGIN_HUB_KEY: group/other-readable", stderr)
                self.assertNotIn("fixture-key", stderr)

    def test_each_file_reads_only_its_own_keys(self):
        values, stderr = self.launch({
            "mesh.env": ("OCEAN_FEDERATION_URL=https://example.invalid\nOCEAN_YOLO_EXTRA=1\n", 0o600),
            "federation.env": (f"OCEAN_MESH_PEERS={self.PEERS}\nOCEAN_FEDERATION_URL=https://bedrock.invalid\n"
                               "OCEAN_LOGIN_HUB_URL=http://mini.invalid:4780\nOCEAN_LOGIN_HUB_KEY=fixture-key\n", 0o600),
        })
        self.assertEqual(values["peers"], "<unset>")
        self.assertEqual(values["federation"], "https://bedrock.invalid")
        self.assertEqual(values["other"], "<unset>")
        self.assertEqual(values["hub_url"], "<unset>")
        self.assertEqual(values["hub_key"], "<unset>")
        self.assertIn("not OCEAN_MESH_PEERS, OCEAN_LOGIN_HUB_URL, OCEAN_LOGIN_HUB_KEY, OCEAN_BIND or OCEAN_ALLOWED_HOSTS=value", stderr)
        self.assertIn("not OCEAN_FEDERATION_*=value", stderr)

    def test_a_group_writable_mesh_env_is_ignored(self):
        values, stderr = self.launch({"mesh.env": (f"OCEAN_MESH_PEERS={self.PEERS}\n"
                                               "OCEAN_LOGIN_HUB_URL=http://mini.invalid:4780\n"
                                               "OCEAN_LOGIN_HUB_KEY=fixture-key\n", 0o620)})
        self.assertEqual(values["peers"], "<unset>")
        self.assertEqual(values["hub_url"], "<unset>")
        self.assertEqual(values["hub_key"], "<unset>")
        self.assertIn("group/other-writable", stderr)


class OpsDocContract(unittest.TestCase):
    """ops/README.md and the uninstall script may only teach install and
    hand-launch steps the current daemon and installer actually accept."""

    README = SOURCE.with_name("README.md")
    UNINSTALL = SOURCE.with_name("uninstall-ocean-daemon.sh")
    TEMPLATE = SOURCE.parent.parent / "deploy" / f"{LABEL}.plist"

    def test_tracked_plist_is_a_rendered_by_installer_template(self):
        # The premise of the README warning: the tracked plist cannot be
        # bootstrapped as-is, only install-ocean-daemon.sh renders it.
        self.assertIn("__OCEAN_HOME__", self.TEMPLATE.read_text())
        installer = SOURCE.read_text()
        self.assertRegex(installer, r'sed "s\|__OCEAN_HOME__\|')

    def test_readme_never_teaches_copying_the_plist_template_into_launchagents(self):
        readme = self.README.read_text()
        # A template copied into ~/Library/LaunchAgents keeps __OCEAN_HOME__ and
        # execs a non-existent launcher under KeepAlive.
        self.assertNotRegex(
            readme,
            r"cp\s+deploy/dev\.risingtides\.ocean-daemon\.plist\s+~/Library/LaunchAgents",
        )
        self.assertNotIn("Equivalent manual steps", readme)
        self.assertIn("__OCEAN_HOME__", readme)

    def test_uninstall_hint_launches_from_a_neutral_directory(self):
        # The daemon refuses to boot from inside a git working tree, so a
        # hand-launch hint must cd out of the repo first.
        hint = self.UNINSTALL.read_text()
        self.assertNotIn("cd <repo>", hint)
        self.assertIn("cd ~ && OCEAN_YOLO=1 <repo>/target/release/ocean-daemon", hint)


if __name__ == "__main__":
    unittest.main()
