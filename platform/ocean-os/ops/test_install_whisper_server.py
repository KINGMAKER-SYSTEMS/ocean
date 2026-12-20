#!/usr/bin/env python3
"""Offline fixtures: redirect copied HOME tokens, never the process HOME.

All brew/network/launchd commands are mocked. Model/filesystem operations are
real in a private temporary tree; plutil lint uses the real tool when available.
"""
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

SOURCE = Path(__file__).with_name("install-whisper-server.sh")
LABEL = "dev.risingtides.ocean-whisper"
MODEL = b"fixture model bytes\n"
SHA = hashlib.sha256(MODEL).hexdigest()
PINNED = "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"

MOCK = r'''
import hashlib, json, os, pathlib, plistlib, signal, subprocess, sys, time
root = pathlib.Path(os.environ["WHISPER_FIXTURE_ROOT"])
path = root / "state.json"
state = json.loads(path.read_text())
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
state["calls"].append([name] + args)
def end(code=0, text=None):
    path.write_text(json.dumps(state))
    if text is not None:
        print(text)
    sys.exit(code)
if name == "uname":
    end(text=state.get("platform", "Darwin"))
if name == "brew":
    if args[:2] == ["list", "--formula"]:
        end(1 if state.get("brew_missing") else 0)
    if args == ["install", "whisper-cpp"]:
        end(1 if state.get("brew_failure") else 0)
    if args == ["--prefix", "whisper-cpp"]:
        end(text=str(root / "formula"))
    end(98)
if name == "whisper-server":
    if args == ["--help"]:
        end(state.get("help_status", 0), state.get("help_text", "  --tmp-dir PATH"))
    end(99)  # The installer must never hand-launch the server.
if name == "curl":
    if args[-1].endswith("/inference"):
        import io, wave
        wav_bytes = sys.stdin.buffer.read()
        with wave.open(io.BytesIO(wav_bytes)) as w:
            frames = w.readframes(w.getnframes())
            state["inference_wav"] = [w.getnchannels(), w.getsampwidth(),
                                      w.getframerate(), w.getnframes(),
                                      len(wav_bytes),
                                      frames == b"\x00\x00" * 16000]
        state["inference_url"] = args[-1]
        state["inference_args"] = args
        state["inference_calls"] = state.get("inference_calls", 0) + 1
        if state.get("mutate_pid_on_inference"):
            state["job_pid"] = state.get("job_pid", 4100) + 100
        if state["inference_calls"] <= state.get("inference_failures", 0):
            end(7, "000")
        end(0, str(state.get("inference_status", 200)))
    if "/raw/main/" in args[-1]:
        end(22 if state.get("pointer_failure") else 0,
            state.get("pointer", "version https://git-lfs.github.com/spec/v1\n"
                      "oid sha256:" + os.environ["WHISPER_FIXTURE_SHA"] + "\nsize 20"))
    if "/resolve/main/" in args[-1] and "-o" in args:
        target = pathlib.Path(args[args.index("-o") + 1])
        payload = state.get("download_text", "fixture model bytes\n").encode("utf-8")
        target.write_bytes(b"bad bytes" if state.get("bad_download") else payload)
        # A download must not replace the destination until verification.
        destination = pathlib.Path(os.environ["OCEAN_WHISPER_FIXTURE_HOME"]) / ".local/share/ocean/whisper/ggml-small.en.bin"
        state["during_download"] = destination.read_text() if destination.exists() else None
        end(22 if state.get("download_failure") else 0)
    end(98)
if name == "shasum":
    assert args == ["-a", "256"]
    digest = hashlib.sha256(sys.stdin.buffer.read()).hexdigest()
    end(text=state.get("digest_override", digest) + "  -")
if name == "launchctl":
    action = args[0]
    if action == "print":
        if state.get("observe_error"):
            end(5)
        if state.get("pending", 0):
            if state.get("unknown_unload"):
                end(5)
            if not state.get("stuck_unload"):
                state["pending"] -= 1
                if state["pending"] == 0:
                    state["loaded"] = False
                    state.pop("job_pid", None)
        if state.get("loaded"):
            job_state = state.get("job_state", "running")
            job_pid = state.get("job_pid", 4100)
            lines = [f"{args[1]} = {{", f"\tstate = {job_state}"]
            if job_state == "running" and job_pid is not None:
                lines.append(f"\tpid = {job_pid}")
            lines.append("}")
            end(0, "\n".join(lines))
        end(113)
    if action == "bootout":
        state["pending"] = 3
        end()
    if action == "bootstrap":
        if state.get("loaded"):
            end(98)
        state["bootstrap_attempts"] = state.get("bootstrap_attempts", 0) + 1
        if state.get("bootstrap_loaded_failure"):
            state["loaded"] = True
            end(5)
        plist = plistlib.loads(pathlib.Path(args[-1]).read_bytes())
        argv = plist["ProgramArguments"]
        port = argv[argv.index("--port") + 1]
        if state.get("pause_port") == port:
            state.pop("pause_port")
            path.write_text(json.dumps(state))
            (root / "paused").touch()
            while not (root / "resume").exists():
                time.sleep(0.01)
        if (state.get("bootstrap_failure") and port == state.get("failure_port", port)) or (state.get("bootstrap_retry") and state["bootstrap_attempts"] < 3):
            end(5)
        plistlib.loads(pathlib.Path(args[-1]).read_bytes())
        model_path = pathlib.Path(argv[argv.index("-m") + 1])
        state.setdefault("bootstrapped_models", []).append(
            model_path.read_text() if model_path.exists() else None
        )
        state["loaded"] = True
        state["active_port"] = port
        state["next_pid"] = state.get("next_pid", 4100) + 1
        state["job_pid"] = state["next_pid"]
        end()
    end(98)
if name == "lsof":
    assert len(args) == 5 and args[0] == "-nP" and args[1].startswith("-i4TCP:")
    assert args[2:] == ["-sTCP:LISTEN", "-F", "pn"]
    port = args[1].split(":", 1)[1]
    if "listener_entries" in state:
        entries = list(state["listener_entries"])
    elif "listener_pids" in state:
        entries = [[p, "127.0.0.1"] for p in state["listener_pids"]]
    elif state.get("loaded") and state.get("active_port") == port and state.get("job_pid"):
        entries = [[state["job_pid"], "127.0.0.1"]]
    else:
        entries = []
    if state.get("extra_listener_pid") is not None:
        entries.append([state["extra_listener_pid"], state.get("extra_listener_addr", "127.0.0.1")])
    if not entries:
        end(1)
    lines = []
    for pid, addr in entries:
        lines.extend([f"p{pid}", "f3", f"n{addr}:{port}"])
    end(0, "\n".join(lines))
if name == "sleep":
    if state.get("pending", 0):
        phase = "unload"
    elif state.get("loaded"):
        phase = "health"
    else:
        phase = "bootstrap"
    if state.get("signal_phase") == phase:
        state.pop("signal_phase")
        path.write_text(json.dumps(state))
        os.kill(os.getppid(), state["signal_number"])
        sys.exit(0)
    end()
if name == "plutil":
    if state.get("lint_failure"):
        end(1)
    try:
        plistlib.loads(pathlib.Path(args[-1]).read_bytes())
    except Exception:
        end(1)
    real = os.environ.get("WHISPER_REAL_PLUTIL")
    if real:
        end(subprocess.run([real] + args, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL).returncode)
    end()
end(98)
'''


class WhisperInstaller(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="whisper-install-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home & | \\ <fixture>"
        self.home.mkdir()
        self.repo = self.root / "repo"
        (self.repo / "ops").mkdir(parents=True)
        (self.repo / "deploy").mkdir()
        self.script = self.repo / "ops" / SOURCE.name
        self.script.write_text(SOURCE.read_text().replace(
            "$HOME", "$OCEAN_WHISPER_FIXTURE_HOME").replace(
            'LAUNCH_PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"',
            f'LAUNCH_PATH="{self.root}/homebrew/bin:{self.root}/local/bin"').replace(
            "/opt/homebrew/bin", str(self.root / "homebrew/bin")).replace(
            "/usr/local/bin", str(self.root / "local/bin")))
        self.template = self.repo / "deploy" / f"{LABEL}.plist"
        shutil.copyfile(SOURCE.parent.parent / "deploy" / self.template.name,
                        self.template)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        mock = self.bin / "mock"
        mock.write_text(f"#!{sys.executable}\n" + MOCK)
        mock.chmod(0o755)
        for name in ("uname", "brew", "curl", "shasum", "launchctl", "lsof", "sleep",
                     "whisper-server", "plutil"):
            (self.bin / name).symlink_to(mock)
        formula = self.root / "formula/bin"
        formula.mkdir(parents=True)
        (formula / "whisper-server").symlink_to(mock)
        self.ffmpeg = self.root / "homebrew/bin/ffmpeg"
        self.ffmpeg.parent.mkdir(parents=True)
        self.ffmpeg.symlink_to(mock)
        self.tmpdir = self.root / "tmp,comma;semi"
        self.tmpdir.mkdir()
        self.env = dict(os.environ, PATH=f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
                        TMPDIR=str(self.tmpdir),
                        WHISPER_FIXTURE_ROOT=str(self.root),
                        OCEAN_WHISPER_FIXTURE_HOME=str(self.home),
                        WHISPER_FIXTURE_SHA=SHA)
        real_plutil = shutil.which("plutil")
        if real_plutil:
            self.env["WHISPER_REAL_PLUTIL"] = real_plutil
        self.state_file = self.root / "state.json"
        self.state_file.write_text(json.dumps({"calls": [], "loaded": False}))
        self.plist = self.home / f"Library/LaunchAgents/{LABEL}.plist"
        self.models = self.home / ".local/share/ocean/whisper"
        self.model = self.models / "ggml-small.en.bin"
        self.conversions = self.home / "Library/Caches/ocean-whisper"

    def configure(self, **values):
        state = self.state()
        state.update(values)
        self.state_file.write_text(json.dumps(state))

    def state(self):
        return json.loads(self.state_file.read_text())

    def run_script(self, *args, ok=True):
        result = subprocess.run(["bash", str(self.script), *args], env=self.env,
                                capture_output=True, text=True)
        if ok:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
        return result

    def install(self, *args, ok=True):
        return self.run_script("--model", "small.en", "--sha256", SHA, *args, ok=ok)

    def calls(self, name, action=None):
        return [c for c in self.state()["calls"]
                if c[0] == name and (action is None or c[1] == action)
                and not c[-1].endswith("/inference")]  # health probes are counted separately

    def seed(self, content=b"previous model"):
        self.models.mkdir(parents=True, exist_ok=True)
        self.model.write_bytes(content)

    def assert_no_staging(self):
        self.assertEqual(list(self.home.rglob(".download.*")), [])
        self.assertEqual(list(self.home.rglob(".ocean-whisper.*")), [])
        self.assertEqual(list(self.tmpdir.glob("ocean-whisper-health.*")), [])
        self.assertFalse((self.home / ".local/share/ocean/.whisper-install-lock").exists())

    def test_help_and_argument_errors_have_no_side_effects(self):
        self.assertIn("Usage:", self.run_script("--help").stdout)
        self.run_script("-h")
        cases = [("--unknown",), ("--model",), ("--port",), ("--sha256",),
                 ("--model", "--port", "8178"), ("--model", "../bad"),
                 ("--model", ""), ("--purge",), ("--sha256", "f" * 63),
                 ("--sha256", "z" * 64)]
        cases += [("--port", p) for p in ("0", "65536", "999999999999999999",
                                          "abc", "-1", "1.2", " 80", "")]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(self.run_script(*args, ok=False).returncode, 64)
        self.assertEqual(self.state()["calls"], [])

    def test_install_renders_valid_template_and_owner_only_files(self):
        self.install("--port", "08179")
        plist = plistlib.loads(self.plist.read_bytes())
        self.assertEqual(plist["Label"], LABEL)
        self.assertEqual(plist["ProgramArguments"][5:], [str(self.bin / "whisper-server"),
                         "--host", "127.0.0.1", "--port", "8179", "-m",
                         str(self.model), "--convert", "--tmp-dir", str(self.conversions)])
        self.assertEqual(plist["WorkingDirectory"], str(self.home))
        self.assertTrue(plist["KeepAlive"])
        self.assertTrue(plist["RunAtLoad"])
        self.assertEqual(plist["ThrottleInterval"], 10)
        self.assertEqual(plist["ProcessType"], "Interactive")
        for key, filename in (("StandardOutPath", "stdout.log"),
                              ("StandardErrorPath", "stderr.log")):
            self.assertEqual(plist[key], str(self.home / "Library/Logs/ocean-whisper" / filename))
        self.assertEqual(plist["EnvironmentVariables"], {
            "PATH": "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"})
        self.assertEqual(self.model.read_bytes(), MODEL)
        for path in (self.model, self.plist):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(self.models.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.conversions.stat().st_mode), 0o700)
        self.assertEqual(len(self.calls("plutil")), 1)
        self.assertEqual([c[1:] for c in self.calls("whisper-server")], [["--help"]])
        self.assert_no_staging()

    def test_default_pinned_sha_and_port_do_not_fetch_pointer(self):
        self.configure(digest_override=PINNED)
        self.run_script()
        self.assertEqual(len(self.calls("curl")), 1)
        self.assertIn("/resolve/main/ggml-large-v3-turbo-q5_0.bin", self.calls("curl")[0][-1])
        self.assertEqual(plistlib.loads(self.plist.read_bytes())["ProgramArguments"][9], "8178")

    def test_other_model_uses_lfs_pointer(self):
        self.run_script("--model", "small.en")
        self.assertEqual(len(self.calls("curl")), 2)
        self.assertIn("/raw/main/ggml-small.en.bin", self.calls("curl")[0][-1])

    def test_uppercase_sha_and_numeric_port_boundaries(self):
        for port in ("1", "65535"):
            with self.subTest(port=port):
                self.run_script("--model", "small.en", "--sha256", SHA.upper(), "--port", port)

    def test_matching_model_is_reused_and_loaded_job_reloads(self):
        self.seed(MODEL)
        self.install()
        self.configure(calls=[])
        self.install()
        self.install()
        self.assertFalse(self.calls("curl"))
        self.assertEqual(len(self.calls("launchctl", "bootout")), 2)
        self.assertEqual(len(self.calls("launchctl", "bootstrap")), 2)
        calls = self.state()["calls"]
        bootout = calls.index(self.calls("launchctl", "bootout")[0])
        bootstrap = calls.index(self.calls("launchctl", "bootstrap")[0])
        self.assertGreaterEqual(len([c for c in calls[bootout:bootstrap]
                                    if c[:2] == ["launchctl", "print"]]), 4)

    def test_bad_existing_model_is_replaced_only_after_download(self):
        self.seed()
        self.install()
        self.assertEqual(self.state()["during_download"], "previous model")
        self.assertEqual(self.model.read_bytes(), MODEL)
        self.assert_no_staging()

    def test_failed_download_or_checksum_preserves_existing_model_and_plist(self):
        for failure in ("bad_download", "download_failure"):
            with self.subTest(failure=failure):
                self.seed()
                self.plist.parent.mkdir(parents=True, exist_ok=True)
                self.plist.write_text("previous plist")
                self.configure(**{failure: True})
                self.install(ok=False)
                self.assertEqual(self.model.read_bytes(), b"previous model")
                self.assertEqual(self.plist.read_text(), "previous plist")
                self.assertFalse(self.calls("launchctl"))
                self.assert_no_staging()
                self.configure(**{failure: False})

    def test_invalid_or_unavailable_pointer_does_not_download(self):
        for pointer in ("not an LFS pointer", "oid sha256:bad", "oid sha256:" + "z" * 64):
            with self.subTest(pointer=pointer):
                self.configure(pointer=pointer)
                self.run_script("--model", "small.en", ok=False)
        self.configure(pointer_failure=True)
        self.run_script("--model", "small.en", ok=False)
        self.assertFalse(any("/resolve/" in c[-1] for c in self.calls("curl")))
        self.assertFalse(self.calls("launchctl"))

    def test_brew_install_and_formula_binary_fallback(self):
        self.configure(brew_missing=True)
        (self.bin / "whisper-server").unlink()
        self.install()
        self.assertEqual(len(self.calls("brew", "install")), 1)
        self.assertEqual(plistlib.loads(self.plist.read_bytes())["ProgramArguments"][5],
                         str(self.root / "formula/bin/whisper-server"))

    def test_ffmpeg_must_be_on_service_path_before_publication(self):
        self.ffmpeg.unlink()
        (self.bin / "ffmpeg").symlink_to(self.bin / "mock")
        result = self.install(ok=False)
        self.assertIn("brew install ffmpeg", result.stderr)
        self.assertFalse(self.calls("curl"))
        self.assertFalse(self.calls("launchctl"))
        self.assertFalse(self.plist.exists())

    def test_required_tmp_dir_capability_is_checked_before_publication(self):
        self.install()
        previous = self.plist.read_bytes()
        for help_text in ("  --convert", "  --tmp-directory PATH"):
            with self.subTest(help_text=help_text):
                self.configure(help_text=help_text, calls=[])
                result = self.install("--port", "8179", ok=False)
                self.assertIn("upgrade Homebrew whisper-cpp", result.stderr)
                self.assertEqual(self.plist.read_bytes(), previous)
                self.assertTrue(self.state()["loaded"])
                self.assertFalse(self.calls("launchctl"))
                self.assertFalse(self.calls("curl"))
                self.assert_no_staging()
        self.configure(help_text="  --tmp-dir PATH", help_status=1)
        self.install()

    def test_conversion_wrapper_cleans_abandoned_recordings_and_forwards_args(self):
        self.install()
        args = plistlib.loads(self.plist.read_bytes())["ProgramArguments"]
        self.assertEqual(args[:2], ["/bin/sh", "-c"])
        stale = self.conversions / "whisper-server-abandoned.wav"
        stale.write_bytes(b"private audio")
        untouched = self.conversions / "unrelated"
        untouched.touch()
        server = self.root / "fake-server"
        server.write_text(f"#!{sys.executable}\nimport sys, pathlib\n"
                          "assert not list(pathlib.Path(sys.argv[sys.argv.index('--tmp-dir') + 1]).glob('whisper-server-*'))\n"
                          "pathlib.Path(sys.argv[sys.argv.index('--tmp-dir') + 1], "
                          "'whisper-server-new.wav').write_bytes(b'new audio')\n"
                          "print(sys.argv[1:])\n")
        server.chmod(0o700)
        args[5] = str(server)
        for _ in range(2):
            result = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("--convert", result.stdout)
            self.assertTrue((self.conversions / "whisper-server-new.wav").exists())
        self.assertTrue(untouched.exists())
        shutil.rmtree(self.conversions)
        result = subprocess.run(args, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(stat.S_IMODE(self.conversions.stat().st_mode), 0o700)
        self.conversions.chmod(0o755)
        result = subprocess.run(args, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(stat.S_IMODE(self.conversions.stat().st_mode), 0o700)
        shutil.rmtree(self.conversions)
        other = self.root / "other-cache"
        other.mkdir()
        self.conversions.symlink_to(other, target_is_directory=True)
        result = subprocess.run(args, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(other.iterdir()), [])
        self.conversions.unlink()
        self.conversions.touch()
        result = subprocess.run(args, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.conversions.unlink()
        self.run_script("--uninstall")
        self.assertFalse(self.conversions.exists())

    def test_directory_or_symlink_model_destination_is_rejected(self):
        self.models.mkdir(parents=True)
        other = self.root / "directory"
        other.mkdir()
        for symlink in (False, True):
            with self.subTest(symlink=symlink):
                if symlink:
                    self.model.symlink_to(other, target_is_directory=True)
                else:
                    self.model.mkdir()
                self.install(ok=False)
                self.assertFalse(self.calls("curl"))
                self.assertFalse(self.calls("launchctl"))
                self.assert_no_staging()
                self.model.unlink() if symlink else self.model.rmdir()

    def test_failed_reinstall_restores_previous_plist_and_supervision(self):
        self.install()
        previous = self.plist.read_bytes()
        self.configure(bootstrap_failure=True, failure_port="8179")
        self.install("--port", "8179", ok=False)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(self.state()["active_port"], "8178")
        self.assert_no_staging()

    def test_interrupted_reload_restores_previous_state_and_status(self):
        self.install()
        previous = self.plist.read_bytes()
        for phase in ("unload", "bootstrap"):
            for sig in (signal.SIGINT, signal.SIGTERM):
                with self.subTest(phase=phase, sig=sig):
                    self.configure(signal_phase=phase, signal_number=int(sig),
                                   bootstrap_failure=True, failure_port="8179")
                    result = self.install("--port", "8179", ok=False)
                    self.assertEqual(result.returncode, 128 + sig)
                    self.assertEqual(self.plist.read_bytes(), previous)
                    self.assertTrue(self.state()["loaded"])
                    self.assertEqual(self.state()["active_port"], "8178")
                    self.assert_no_staging()

    def test_interrupted_reload_retains_backup_when_recovery_fails(self):
        self.install()
        previous = self.plist.read_bytes()
        self.configure(signal_phase="bootstrap", signal_number=int(signal.SIGTERM),
                       bootstrap_failure=True)
        result = self.install("--port", "8179", ok=False)
        self.assertEqual(result.returncode, 143)
        self.assertIn("recovery is unproven", result.stderr)
        self.assertEqual(self.plist.read_bytes(), previous)
        backups = list(self.plist.parent.glob(".ocean-whisper.backup.*"))
        self.assertEqual([p.read_bytes() for p in backups], [previous])
        self.assertFalse((self.home / ".local/share/ocean/.whisper-install-lock").exists())

    def test_install_and_uninstall_cannot_overlap_promotion_or_recovery(self):
        self.install()
        previous = self.plist.read_bytes()
        for port in ("8179", "8178"):  # Pause during promotion, then during recovery.
            (self.root / "paused").unlink(missing_ok=True)
            (self.root / "resume").unlink(missing_ok=True)
            self.configure(pause_port=port, bootstrap_failure=True, failure_port="8179")
            with subprocess.Popen(["bash", str(self.script), "--model", "small.en",
                                   "--sha256", SHA, "--port", "8179"], env=self.env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as first:
                try:
                    deadline = time.monotonic() + 10
                    while not (self.root / "paused").exists():
                        self.assertIsNone(first.poll(), "installer exited before the barrier")
                        self.assertLess(time.monotonic(), deadline, "bootstrap barrier timed out")
                        time.sleep(0.01)
                    for args in ((), ("--uninstall", "--purge")):
                        result = self.run_script(*args, ok=False)
                        self.assertIn("Another Whisper operation", result.stderr)
                        self.assertTrue(self.model.exists())
                finally:
                    (self.root / "resume").touch()
                    first.communicate(timeout=20)
            self.assertNotEqual(first.returncode, 0)
            self.assertEqual(self.plist.read_bytes(), previous)
            self.assertTrue(self.state()["loaded"])
            self.assertEqual(self.state()["active_port"], "8178")
            self.assert_no_staging()
        self.run_script("--uninstall")
        self.assert_no_staging()

    def test_failed_reinstall_recovery_retains_backup_and_reports_unproven(self):
        self.install()
        previous = self.plist.read_bytes()
        self.configure(bootstrap_failure=True)
        result = self.install("--port", "8179", ok=False)
        self.assertIn("recovery is unproven", result.stderr)
        self.assertEqual(self.plist.read_bytes(), previous)
        backups = list(self.plist.parent.glob(".ocean-whisper.backup.*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), previous)
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)

    def test_failed_reinstall_of_unloaded_job_preserves_unloaded_state(self):
        self.install()
        previous = self.plist.read_bytes()
        self.configure(loaded=False, bootstrap_failure=True, failure_port="8179")
        self.install("--port", "8179", ok=False)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertFalse(self.state()["loaded"])
        self.assert_no_staging()

    def test_observation_failure_preserves_previous_plist_and_loaded_job(self):
        self.install()
        previous = self.plist.read_bytes()
        self.configure(observe_error=True)
        self.install("--port", "8179", ok=False)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(len(self.calls("launchctl", "bootstrap")), 1)
        self.assert_no_staging()

    def test_platform_and_brew_failure_stop_before_network_or_launchd(self):
        self.configure(platform="Linux")
        self.install(ok=False)
        self.assertFalse(self.calls("brew"))
        self.configure(platform="Darwin", brew_missing=True, brew_failure=True)
        self.install(ok=False)
        self.assertFalse(self.calls("curl"))
        self.assertFalse(self.calls("launchctl"))

    def test_invalid_plist_or_placeholder_preserves_previous_plist(self):
        self.plist.parent.mkdir(parents=True)
        self.plist.write_text("previous plist")
        self.configure(lint_failure=True)
        self.install(ok=False)
        self.configure(lint_failure=False)
        self.template.write_text(self.template.read_text().replace("Interactive", "__UNKNOWN__"))
        self.install(ok=False)
        self.assertEqual(self.plist.read_text(), "previous plist")
        self.assertFalse(self.calls("launchctl"))
        self.assert_no_staging()

    def test_unknown_launchd_status_and_unload_timeout_never_bootstrap(self):
        for failure in ("observe_error", "unknown_unload", "stuck_unload"):
            with self.subTest(failure=failure):
                self.configure(loaded=True, pending=0, **{failure: True})
                self.install(ok=False)
                self.assertFalse(self.calls("launchctl", "bootstrap"))
                self.configure(**{failure: False})

    def test_bootstrap_retries_only_while_absent(self):
        self.configure(bootstrap_retry=True)
        self.install()
        self.assertEqual(self.state()["bootstrap_attempts"], 3)
        self.configure(loaded=False, bootstrap_attempts=0, bootstrap_retry=False,
                       bootstrap_loaded_failure=True)
        self.install(ok=False)
        self.assertEqual(self.state()["bootstrap_attempts"], 1)

    def test_bootstrap_failure_is_bounded(self):
        self.configure(bootstrap_failure=True)
        self.install(ok=False)
        self.assertEqual(self.state()["bootstrap_attempts"], 11)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.state()["loaded"])
        self.assert_no_staging()

    def test_silent_wav_health_check_reports_endpoint(self):
        result = self.install("--port", "8179")
        state = self.state()
        self.assertEqual(state["inference_wav"], [1, 2, 16000, 16000, 32044, True])
        self.assertEqual(state["inference_url"], "http://127.0.0.1:8179/inference")
        self.assertEqual(state["inference_args"][0], "-q")
        self.assertIn("file=@-;filename=silence.wav;type=audio/wav", state["inference_args"])
        self.assertIn("response_format=json", state["inference_args"])
        self.assert_no_staging()
        self.assertIn("voice.stt.local_url", result.stdout)
        self.assertIn("http://127.0.0.1:8179/inference", result.stdout)

    def test_health_check_retries_until_ready(self):
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "5"
        self.configure(inference_failures=2)
        self.install()
        self.assertEqual(self.state()["inference_calls"], 3)

    def test_health_check_failure_is_bounded_and_points_to_log(self):
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "3"
        self.configure(inference_status=503)
        result = self.install(ok=False)
        self.assertEqual(self.state()["inference_calls"], 3)
        self.assertIn(str(self.home / "Library/Logs/ocean-whisper/stderr.log"), result.stderr)
        self.assertNotIn("voice.stt.local_url", result.stdout)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.model.exists())
        self.assertFalse(self.state()["loaded"])
        self.assert_no_staging()

    def test_failed_health_check_restores_previous_plist_and_supervision(self):
        self.install()
        previous = self.plist.read_bytes()
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "2"
        self.configure(inference_status=503)
        result = self.install("--port", "8179", ok=False)
        self.assertIn(str(self.home / "Library/Logs/ocean-whisper/stderr.log"), result.stderr)
        self.assertNotIn("voice.stt.local_url", result.stdout)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(self.state()["active_port"], "8178")
        self.assert_no_staging()

    def test_failed_health_check_restores_replaced_model_bytes(self):
        self.install()
        previous_plist = self.plist.read_bytes()
        candidate_text = "candidate replacement model bytes\n"
        candidate_sha = hashlib.sha256(candidate_text.encode("utf-8")).hexdigest()
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "2"
        self.configure(download_text=candidate_text, inference_status=503,
                       bootstrapped_models=[])
        result = self.run_script("--model", "small.en", "--sha256", candidate_sha, ok=False)
        self.assertIn(str(self.home / "Library/Logs/ocean-whisper/stderr.log"), result.stderr)
        self.assertEqual(self.model.read_bytes(), MODEL)
        self.assertEqual(self.plist.read_bytes(), previous_plist)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(self.state()["bootstrapped_models"],
                         [candidate_text, MODEL.decode("utf-8")])
        self.assert_no_staging()

    def test_interrupted_health_probe_restores_previous_state_and_status(self):
        self.install()
        previous = self.plist.read_bytes()
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "3"
        for sig in (signal.SIGINT, signal.SIGTERM):
            with self.subTest(sig=sig):
                self.configure(signal_phase="health", signal_number=int(sig),
                               inference_failures=3, inference_calls=0)
                result = self.install("--port", "8179", ok=False)
                self.assertEqual(result.returncode, 128 + sig)
                self.assertEqual(self.plist.read_bytes(), previous)
                self.assertTrue(self.state()["loaded"])
                self.assertEqual(self.state()["active_port"], "8178")
                self.assert_no_staging()

    def test_health_check_rejects_foreign_or_unowned_listener(self):
        self.install()
        previous = self.plist.read_bytes()
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "2"
        cases = [
            ("foreign_pid", {"listener_pids": [9999]}),
            ("shared_loopback_listener", {"extra_listener_pid": 9999,
                                          "extra_listener_addr": "127.0.0.1"}),
            ("shared_wildcard_listener", {"extra_listener_pid": 9999,
                                          "extra_listener_addr": "*"}),
            ("not_running", {"job_state": "spawn scheduled", "listener_pids": [9999]}),
            ("pid_changed_mid_probe", {"mutate_pid_on_inference": True}),
        ]
        for label, overrides in cases:
            with self.subTest(case=label):
                state = self.state()
                for key in ("listener_pids", "listener_entries", "extra_listener_pid",
                            "extra_listener_addr", "job_state", "mutate_pid_on_inference"):
                    state.pop(key, None)
                state.update(inference_status=200, inference_calls=0, **overrides)
                self.state_file.write_text(json.dumps(state))
                result = self.install("--port", "8179", ok=False)
                self.assertIn(str(self.home / "Library/Logs/ocean-whisper/stderr.log"),
                              result.stderr)
                self.assertNotIn("voice.stt.local_url", result.stdout)
                self.assertEqual(self.plist.read_bytes(), previous)
                self.assertTrue(self.state()["loaded"])
                self.assertEqual(self.state()["active_port"], "8178")
                self.assert_no_staging()

    def test_health_check_ignores_unrelated_ipv4_listener(self):
        self.configure(extra_listener_pid=9999, extra_listener_addr="192.168.1.50")
        result = self.install("--port", "8179")
        self.assertIn("http://127.0.0.1:8179/inference", result.stdout)
        self.assert_no_staging()

    def test_real_curl_probe_ignores_curlrc_and_special_tmpdir(self):
        real_curl = shutil.which("curl")
        if not real_curl:
            self.skipTest("curl is not available")
        from http.server import BaseHTTPRequestHandler, HTTPServer
        import threading

        seen = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length)
                seen.append((self.command, self.path, body))
                self.send_response(200)
                self.end_headers()

            def do_GET(self):
                seen.append((self.command, self.path, b""))
                self.send_response(405)
                self.end_headers()

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        self.seed(MODEL)  # Avoid any external download; curl is only used for /inference.
        (self.bin / "curl").unlink()
        (self.bin / "curl").symlink_to(real_curl)
        curl_home = self.root / "curl-home"
        curl_home.mkdir()
        (curl_home / ".curlrc").write_text('request = "GET"\n')
        self.env["CURL_HOME"] = str(curl_home)
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "2"

        result = self.install("--port", str(port))
        self.assertIn(f"http://127.0.0.1:{port}/inference", result.stdout)
        self.assertEqual(len(seen), 1)
        method, path, body = seen[0]
        self.assertEqual((method, path), ("POST", "/inference"))
        self.assertIn(b'filename="silence.wav"', body)
        self.assertIn(b"RIFF", body)
        self.assert_no_staging()

    def test_health_attempts_must_be_positive_integer(self):
        for value in ("0", "abc", "-1", ""):
            with self.subTest(value=value):
                self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = value
                if value == "":
                    self.install()  # empty falls back to the default
                else:
                    self.assertEqual(self.install(ok=False).returncode, 64)

    def test_uninstall_ignores_invalid_health_attempts(self):
        self.install()
        self.env["OCEAN_WHISPER_HEALTH_ATTEMPTS"] = "not-a-number"
        self.run_script("--uninstall")
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.state()["loaded"])
        self.assertTrue(self.model.exists())
        self.run_script("--uninstall", "--purge")
        self.assertFalse(self.models.exists())

    def test_uninstall_retains_models_then_purge_removes_them(self):
        self.install()
        self.run_script("--uninstall")
        self.assertFalse(self.plist.exists())
        self.assertEqual(self.model.read_bytes(), MODEL)
        self.assertFalse(self.state()["loaded"])
        self.run_script("--uninstall", "--purge")
        self.assertFalse(self.models.exists())
        self.assertTrue((self.home / "Library/Logs/ocean-whisper").is_dir())
        self.assertEqual(len(self.calls("brew")), 1)  # install only

    def test_uninstall_observation_failure_keeps_plist_and_models(self):
        self.install()
        self.configure(observe_error=True)
        self.run_script("--uninstall", "--purge", ok=False)
        self.assertTrue(self.plist.exists())
        self.assertTrue(self.model.exists())


if __name__ == "__main__":
    unittest.main()
