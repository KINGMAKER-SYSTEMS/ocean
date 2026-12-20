"""A scripted pilot that speaks PILOT.md over a Unix socket, for self-tests.

It accepts the real methods (say, stop, resume, decide, status, tasks,
shutdown) plus one fake-only method, `_bind {task_json, suite, bench, manifest,
server, run, mode, events_out}`, which tells it which task the next `say` is
about. Work is done by a stand-in process (standin.py), so effects come from a
separate pid exactly as they would from a real assistant.
"""
import itertools
import json
import os
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


class FakePilot:
    def __init__(self, path):
        self.path = str(path)
        if os.path.exists(self.path):
            os.unlink(self.path)
        self.srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.srv.bind(self.path)
        os.chmod(self.path, 0o600)
        self.srv.listen(4)
        self.clients = []
        self.lock = threading.Lock()
        self.bind = {}
        self.proc = None
        self.state = "idle"
        self.task_ids = itertools.count(1)
        self.task_id = None
        self.t_say = None
        self.first_action = None
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                c, _ = self.srv.accept()
            except OSError:
                return
            f = c.makefile("rw")
            with self.lock:
                self.clients.append(f)
            threading.Thread(target=self._serve, args=(f,), daemon=True).start()

    def emit(self, event, **kw):
        line = json.dumps(dict(kw, event=event, ts=time.time())) + "\n"
        with self.lock:
            for f in list(self.clients):
                try:
                    f.write(line)
                    f.flush()
                except OSError:
                    pass

    def set_state(self, s, detail=None):
        self.state = s
        self.emit("state", state=s, detail=detail)

    def _send(self, cmd):
        if self.proc and self.proc.poll() is None:
            try:
                self.proc.stdin.write(cmd + "\n")
                self.proc.stdin.flush()
            except OSError:
                pass

    def _watch(self, proc, tid):
        for line in proc.stdout:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            what = msg.get("say")
            if what == "ask_review":
                self.set_state("review")
                task = json.loads(Path(self.bind["task_json"]).read_text())
                self.emit("review", task_id=tid, title="Confirm", detail=task.get("review", {}).get("action", ""), risk="high")
            elif what in ("done", "stopped"):
                ms = int((time.time() - self.t_say) * 1000)
                self.emit("task_done", task_id=tid, ok=what == "done", summary=what, steps=0, ms=ms, first_action_ms=None)
                self.set_state("stopped" if what == "stopped" else "idle")

    def _serve(self, f):
        for line in f:
            try:
                req = json.loads(line)
            except ValueError:
                continue
            m, p = req.get("method"), req.get("params") or {}
            res = {}
            if m == "_bind":
                self.bind = p
            elif m == "say":
                text = p.get("text", "")
                self.emit("heard", text=text, source=p.get("source", "text"), final=True)
                task = json.loads(Path(self.bind["task_json"]).read_text()) if self.bind else {}
                fus = {fu["text"]: fu["kind"] for fu in task.get("followups", [])}
                if text in fus:  # a follow-up utterance, never a new task
                    kind = fus[text]
                    if self.proc and self.proc.poll() is None:
                        self.emit("interrupted", task_id=self.task_id, by="voice", ms=0)
                        self._send("stop" if kind == "stop" else "correction")
                    if kind == "stop":
                        self.set_state("stopped")
                else:
                    self.task_id = "t%d" % next(self.task_ids)
                    self.t_say = time.time()
                    self.set_state("thinking")
                    b = self.bind
                    args = [sys.executable, str(HERE / "standin.py"), "--task-json", b["task_json"], "--suite", b.get("suite", "real"),
                            "--mode", b.get("mode", "good"), "--think-ms", str(b.get("think_ms", 300)), "--step-ms", str(b.get("step_ms", 150))]
                    for k in ("bench", "manifest", "server", "run", "events_out"):
                        if b.get(k):
                            args += ["--" + k.replace("_", "-"), str(b[k])]
                    self.proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                    threading.Thread(target=self._watch, args=(self.proc, self.task_id), daemon=True).start()
                    self.set_state("acting")
                res = {"turn_id": self.task_id}
            elif m == "stop":
                self._send("stop")
                self.set_state("stopped")
                res = {"state": "stopped"}
            elif m == "resume":
                if self.state == "stopped":
                    self.set_state("idle")
                res = {"state": self.state}
            elif m == "decide":
                self.emit("review_result", decision=p.get("decision"), via="api")
                self._send("allow" if p.get("decision") == "allow" else "deny")
                self.set_state("acting")
                res = {"ok": True}
            elif m == "_end":
                if self.proc and self.proc.poll() is None:
                    self.proc.kill()
                    self.proc.wait()
            elif m == "_user_input":
                self._send("user_input")
                self.emit("interrupted", task_id=self.task_id, by="user_input", ms=0)
            elif m == "status":
                res = {"state": self.state, "task": {"id": self.task_id}, "session_id": "fake",
                       "models": {"planner": "scripted", "grounder": "scripted"}, "deskd": {"version": "none"}}
            elif m == "tasks":
                res = {"tasks": []}
            elif m == "shutdown":
                res = {"ok": True}
            f.write(json.dumps({"id": req.get("id"), "result": res}) + "\n")
            f.flush()

    def close(self):
        if self.proc and self.proc.poll() is None:
            self.proc.kill()
        self.srv.close()
        try:
            os.unlink(self.path)
        except OSError:
            pass
