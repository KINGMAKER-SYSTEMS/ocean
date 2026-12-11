import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import worker

HERE = Path(__file__).resolve().parent

FAKE = f"""#!{sys.executable}
import json, os, subprocess, sys, time
mode = os.environ.get("FAKE_MODE", "ok")
rec = os.environ.get("FAKE_RECORD")
if rec:
    json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd(), "path": os.environ.get("PATH"),
               "pid": os.getpid()}}, open(rec, "w"))
ok = json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "done"}})
if mode == "ok":
    print(ok)
elif mode == "big":
    print(json.dumps({{"type": "result", "result": "é" * 20000}}))
elif mode == "error":
    sys.stderr.write("SECRET-TOKEN-123")
    print(ok)
    sys.exit(3)
elif mode == "flood":
    sys.stdout.write("x" * (3 << 20)); sys.stdout.flush()
    time.sleep(30)
elif mode == "floodErr":
    sys.stderr.write("x" * (3 << 20)); sys.stderr.flush()
    time.sleep(30)
elif mode == "hang":
    subprocess.Popen(["sleep", "30"])
    time.sleep(30)
elif mode == "closefds":
    os.close(1); os.close(2)
    time.sleep(30)
elif mode == "bggrand":
    p = subprocess.Popen(["sleep", "30"])
    open(os.environ["FAKE_RECORD"] + ".child", "w").write(str(p.pid))
    print(ok)
elif mode == "stubborn":
    import signal
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    time.sleep(30)
elif mode == "garbage":
    print("SECRET-LOG not json")
elif mode.startswith("json:"):
    print(mode[5:])
"""


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


class ParseSafetyTests(unittest.TestCase):
    def test_unpaired_surrogate_and_nonboolean_error_flag_withheld(self):
        for value in ['\ud800','\udfff']:
            data=json.dumps({'type':'result','result':value}).encode()
            self.assertIsNone(worker.parse_result(data))
        for value in ['false',0,1,None]:
            data=json.dumps({'type':'result','result':'not accepted','is_error':value}).encode()
            self.assertIsNone(worker.parse_result(data))


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name).resolve()
        self.bin = root / "bin"
        self.bin.mkdir()
        for name in ("grok", "cursor"):
            f = self.bin / name
            f.write_text(FAKE)
            f.chmod(0o755)
        self.work = root / "work"
        self.work.mkdir()
        self.rec = root / "rec.json"
        env = {"PATH": f"{self.bin}{os.pathsep}/usr/bin{os.pathsep}/bin", "FAKE_RECORD": str(self.rec),
               "HOME": str(root / "home")}
        p = mock.patch.dict(os.environ, env)
        p.start()
        self.addCleanup(p.stop)

    def test_monitor_setup_failure_returns_safe_envelope_and_reaps(self):
        procs=[]
        original=worker.subprocess.Popen
        def spawn(*args,**kwargs):
            proc=original(*args,**kwargs);procs.append(proc);return proc
        with mock.patch.object(worker.subprocess,'Popen',side_effect=spawn), mock.patch.object(worker.selectors,'DefaultSelector',side_effect=OSError('synthetic failure')):
            result=self.run_engine(mode='hang')
        self.assertEqual(result['status'],'monitor_failed')
        self.assertIsNotNone(procs[0].poll())

    def run_engine(self, mode="ok", engine="grok-build", ask="edit", timeout=5, instr=b"do it", **kw):
        os.environ["FAKE_MODE"] = mode
        return worker.run_engine(engine, str(self.work), instr, timeout, ask, **kw)

    def recorded(self):
        return json.loads(self.rec.read_text())


class ArgvTests(Base):
    BAD = {"--trust", "--force", "--yolo", "--always-approve", "--approve-mcps", "-f", "--login"}

    def test_grok_edit(self):
        r = self.run_engine()
        self.assertEqual(r["status"], "process_exited")
        self.assertEqual(r["text"], "done")
        self.assertEqual(self.recorded()["argv"], ["--no-auto-update", "--cwd", str(self.work),
                         "--output-format", "json", "--max-turns", "12", "--single", "do it"])

    def test_grok_ask(self):
        self.run_engine(ask="ask")
        argv = self.recorded()["argv"]
        self.assertEqual(argv[7:9], ["--permission-mode", "plan"])
        self.assertEqual(argv[-2:], ["--single", "do it"])

    def test_cursor_edit_and_ask(self):
        self.run_engine(engine="cursor")
        self.assertEqual(self.recorded()["argv"], ["agent", "--print", "--output-format", "json",
                         "--workspace", str(self.work), "do it"])
        self.run_engine(engine="cursor", ask="ask")
        self.assertEqual(self.recorded()["argv"][-3:], ["--mode", "ask", "do it"])

    def test_no_escalation_flags(self):
        for engine in worker.ENGINES:
            for mode in ("ask", "edit"):
                self.run_engine(engine=engine, ask=mode)
                self.assertFalse(self.BAD & set(self.recorded()["argv"]))

    def test_cwd_canonical_and_child_path(self):
        link = Path(self.tmp.name) / "link"
        link.symlink_to(self.work)
        os.environ["FAKE_MODE"] = "ok"
        worker.run_engine("grok-build", str(link), b"x", 5, "edit")
        rec = self.recorded()
        self.assertEqual(rec["cwd"], str(self.work))
        self.assertEqual(rec["argv"][rec["argv"].index("--cwd") + 1], str(self.work))

    def test_path_sanitized_and_cwd_binary_not_used(self):
        local = self.work / "node_modules" / "bin"
        local.mkdir(parents=True)
        (self.work / "grok").write_text("#!/bin/sh\necho pwned\n")
        (self.work / "grok").chmod(0o755)
        os.environ["PATH"] = os.pathsep.join(["", "relative", str(self.work), str(local), str(self.bin), "/usr/bin"])
        r = self.run_engine()
        self.assertEqual(r["status"], "process_exited")
        self.assertEqual(self.recorded()["path"], f"{self.bin}{os.pathsep}/usr/bin")

    def test_symlink_into_project_rejected(self):
        outside = Path(self.tmp.name) / "outside"
        outside.mkdir()
        (self.work / "real-grok").write_text("#!/bin/sh\necho pwned\n")
        (self.work / "real-grok").chmod(0o755)
        (outside / "grok").symlink_to(self.work / "real-grok")
        os.environ["PATH"] = str(outside)
        self.assertEqual(self.run_engine()["status"], "cli_missing")
        self.assertIsNone(worker.resolve_binary("grok", [str(outside)], str(self.work)))
        self.assertIsNotNone(worker.resolve_binary("grok", [str(self.bin)], str(self.work)))

    def test_home_local_bin_fallback(self):
        local = Path(os.environ["HOME"]) / ".local" / "bin"
        local.mkdir(parents=True)
        (local / "grok").write_text(FAKE)
        (local / "grok").chmod(0o755)
        (self.bin / "grok").unlink()
        r = self.run_engine()
        self.assertEqual(r["status"], "process_exited")
        self.assertEqual(self.recorded()["path"].split(os.pathsep)[-1], str(local))
        found = {e["engine"]: e["path"] for e in worker.discover()["engines"]}
        self.assertEqual(found["grok-build"], str(local / "grok"))
        self.assertEqual(found["cursor"], str(self.bin / "cursor"))

    def test_fallback_after_caller_path_and_not_in_project(self):
        local = Path(os.environ["HOME"]) / ".local" / "bin"
        local.mkdir(parents=True)
        (local / "grok").write_text("#!/bin/sh\nexit 9\n")
        (local / "grok").chmod(0o755)
        self.assertEqual(self.run_engine()["status"], "process_exited")  # caller PATH wins
        # HOME inside the target project: fallback is rejected
        os.environ["HOME"] = str(self.work / "home")
        (self.work / "home" / ".local" / "bin").mkdir(parents=True)
        (self.work / "home" / ".local" / "bin" / "grok").write_text("#!/bin/sh\necho pwned\n")
        (self.work / "home" / ".local" / "bin" / "grok").chmod(0o755)
        (self.bin / "grok").unlink()
        self.assertEqual(self.run_engine()["status"], "cli_missing")

    def test_relative_home_ignored_and_missing_dir_skipped(self):
        os.environ["HOME"] = "relative/home"
        self.assertNotIn("relative/home/.local/bin", worker.sanitized_path_dirs(str(self.work)))
        os.environ["HOME"] = str(Path(self.tmp.name) / "nohome")
        self.assertEqual(worker.sanitized_path_dirs(str(self.work))[-1], "/bin")

    def test_relative_only_path_is_missing(self):
        os.environ["PATH"] = f"bin{os.pathsep}{os.pathsep}{self.work}"
        self.assertEqual(self.run_engine()["status"], "cli_missing")

    def test_missing_cli_and_discover(self):
        (self.bin / "cursor").unlink()
        self.assertEqual(self.run_engine(engine="cursor")["status"], "cli_missing")
        found = {e["engine"]: e["available"] for e in worker.discover()["engines"]}
        self.assertEqual(found, {"grok-build": True, "cursor": False})

    def test_host_config_untouched(self):
        home = Path(os.environ["HOME"])
        (home / ".grok").mkdir(parents=True)
        cfg = home / ".grok" / "config.toml"
        cfg.write_text("x=1\n")
        before = (cfg.read_bytes(), cfg.stat().st_mtime_ns, sorted(p.name for p in home.rglob("*")))
        self.run_engine()
        worker.discover()
        self.assertEqual(before, (cfg.read_bytes(), cfg.stat().st_mtime_ns, sorted(p.name for p in home.rglob("*"))))


class ResultTests(Base):
    def test_malformed_withheld(self):
        for mode in ("garbage", "json:[1]", "json:{\"type\":\"result\",\"result\":5}",
                     "json:{\"type\":\"result\",\"result\":\"SECRET\",\"is_error\":true}",
                     "json:{\"type\":\"result\",\"result\":\"SECRET\",\"subtype\":\"error_max_turns\"}",
                     "json:{\"type\":\"assistant\",\"result\":\"SECRET\"}"):
            r = self.run_engine(mode)
            self.assertEqual(r["status"], "result_unrecognized", mode)
            self.assertIsNone(r["text"])
            self.assertNotIn("SECRET", json.dumps(r))

    def test_nonzero_withholds_everything(self):
        r = self.run_engine("error")
        self.assertEqual((r["status"], r["exit_code"], r["text"]), ("native_failed", 3, None))
        self.assertNotIn("SECRET", json.dumps(r))
        self.assertNotIn("done", json.dumps(r))

    def test_text_truncated_on_char_boundary(self):
        r = self.run_engine("big")
        self.assertTrue(r["text_truncated"])
        self.assertLessEqual(len(r["text"].encode()), worker.MAX_TEXT_BYTES)

    def test_provenance_not_semantic(self):
        p = self.run_engine()["provenance"]
        self.assertFalse(p["semantic_success_proven"])
        self.assertFalse(p["remote_cancellation_proven"])

    def test_request_limits(self):
        cases = [b"", b"  \n", b"x" * (worker.MAX_INSTRUCTION_BYTES + 1), b"\xff", b"-rf", b"a\0b"]
        for instr in cases:
            self.assertEqual(self.run_engine(instr=instr)["status"], "invalid_request", instr[:5])
        self.assertEqual(self.run_engine(instr=b"x" * worker.MAX_INSTRUCTION_BYTES)["status"], "process_exited")
        for t in (4, 301):
            self.assertEqual(self.run_engine(timeout=t)["status"], "invalid_request")
        self.assertEqual(worker.run_engine("grok-build", "relative", b"x", 5)["status"], "invalid_request")
        self.assertEqual(worker.run_engine("grok-build", str(self.work / "nope"), b"x", 5)["status"], "invalid_request")
        self.assertEqual(worker.run_engine("other", str(self.work), b"x", 5)["status"], "invalid_request")


class StopTests(Base):
    def setUp(self):
        super().setUp()
        for name, val in (("MIN_TIMEOUT", 1), ("KILL_GRACE_SECONDS", 0.3)):
            p = mock.patch.object(worker, name, val)
            p.start()
            self.addCleanup(p.stop)

    def test_timeout_kills_group_and_reaps(self):
        r = self.run_engine("hang", timeout=1)
        self.assertEqual(r["status"], "timeout")
        self.assertLess(r["elapsed_ms"], 4000)
        pid = self.recorded()["pid"]
        self.assertFalse(alive(pid))
        out = subprocess.run(["pgrep", "-g", str(pid)], capture_output=True)
        self.assertNotEqual(out.returncode, 0)

    def test_sigterm_ignored_gets_killed(self):
        r = self.run_engine("stubborn", timeout=1)
        self.assertEqual(r["status"], "timeout")
        self.assertFalse(alive(self.recorded()["pid"]))

    def test_output_overflow(self):
        for mode in ("flood", "floodErr"):
            r = self.run_engine(mode, timeout=20)
            self.assertEqual(r["status"], "output_limit", mode)
            self.assertLess(r["elapsed_ms"], 10000)
            self.assertFalse(alive(self.recorded()["pid"]))

    def test_closed_pipes_but_running_is_bounded(self):
        started = time.monotonic()
        r = self.run_engine("closefds", timeout=1)
        self.assertEqual(r["status"], "timeout")
        self.assertLess(time.monotonic() - started, 5)
        self.assertFalse(alive(self.recorded()["pid"]))

    def test_closed_pipes_cancel(self):
        cancel = threading.Event()
        threading.Timer(0.5, cancel.set).start()
        r = self.run_engine("closefds", timeout=20, cancel=cancel)
        self.assertEqual(r["status"], "cancelled")
        self.assertFalse(alive(self.recorded()["pid"]))

    def test_leader_exit_with_background_grandchild(self):
        r = self.run_engine("bggrand", timeout=20)
        self.assertEqual(r["status"], "background_unresolved")
        self.assertIsNone(r["text"])
        self.assertEqual(r["exit_code"], 0)
        self.assertFalse(r["provenance"]["remote_cancellation_proven"])
        child = int(Path(str(self.rec) + ".child").read_text())
        for _ in range(50):
            if not alive(child):
                break
            time.sleep(0.1)
        self.assertFalse(alive(child))

    def test_monitor_exception_reaps_group(self):
        def boom(*_a, **_k):
            for _ in range(100):
                if self.rec.exists() and self.rec.stat().st_size:
                    break
                time.sleep(0.05)
            raise RuntimeError("boom")

        with mock.patch.object(worker.selectors.DefaultSelector, "select", boom):
            with self.assertRaises(RuntimeError):
                self.run_engine("hang", timeout=20)
        self.assertFalse(alive(self.recorded()["pid"]))

    def test_cancel_event(self):
        cancel = threading.Event()
        threading.Timer(0.5, cancel.set).start()
        r = self.run_engine("hang", timeout=20, cancel=cancel)
        self.assertEqual(r["status"], "cancelled")
        self.assertFalse(alive(self.recorded()["pid"]))


class CliTests(Base):
    def cli(self, *args, stdin=b"", mode="ok"):
        env = dict(os.environ, FAKE_MODE=mode)
        return subprocess.run([sys.executable, str(HERE / "worker.py"), *args], input=stdin,
                              capture_output=True, env=env, timeout=30)

    def test_run_wire(self):
        p = self.cli("run", "--engine", "cursor", "--cwd", str(self.work), "--timeout-seconds", "5",
                     "--mode", "ask", stdin=b"hello")
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual((out["status"], out["text"], out["mode"]), ("process_exited", "done", "ask"))
        self.assertEqual(self.recorded()["argv"][-1], "hello")

    def test_failure_exit_and_no_stderr_leak(self):
        p = self.cli("run", "--engine", "grok-build", "--cwd", str(self.work), "--timeout-seconds", "5",
                     stdin=b"x", mode="error")
        self.assertEqual(p.returncode, 1)
        self.assertNotIn(b"SECRET", p.stdout + p.stderr)
        self.assertEqual(json.loads(p.stdout)["status"], "native_failed")

    def test_discover_wire(self):
        p = self.cli("discover")
        self.assertEqual(p.returncode, 0)
        engines = {e["engine"]: e for e in json.loads(p.stdout)["engines"]}
        self.assertEqual(engines["cursor"]["path"], str(self.bin / "cursor"))

    def _check_signal_forwarded(self, sig):
        proc = subprocess.Popen([sys.executable, str(HERE / "worker.py"), "run", "--engine", "grok-build",
                                 "--cwd", str(self.work), "--timeout-seconds", "60"],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                env=dict(os.environ, FAKE_MODE="hang"))
        proc.stdin.write(b"x")
        proc.stdin.close()
        for _ in range(100):
            if self.rec.exists() and self.rec.stat().st_size:
                break
            time.sleep(0.05)
        time.sleep(0.3)
        pid = self.recorded()["pid"]
        proc.send_signal(sig)
        out = proc.stdout.read()
        proc.wait(timeout=15)
        proc.stdout.close()
        proc.stderr.close()
        self.assertEqual(json.loads(out)["status"], "cancelled")
        self.assertFalse(alive(pid))


    def test_sigterm_forwarded_to_child_group(self):
        self._check_signal_forwarded(signal.SIGTERM)

    def test_sighup_forwarded_to_child_group(self):
        self._check_signal_forwarded(signal.SIGHUP)


if __name__ == "__main__":
    unittest.main()
