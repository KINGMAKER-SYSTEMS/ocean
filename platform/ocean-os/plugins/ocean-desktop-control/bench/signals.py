"""Timing signals, all on one wall clock (time.time()).

Two independent observers feed one Timeline:

* KitObserver: `benchkit watch --trace --moves [--screen]`, the bench's own
  listen-only tap. It reports every input event with the posting pid, including
  deskd's own events, so the pilot and an external assistant are timed the same
  way. With --screen it adds screen-change and system-audio events.
* DeskdObserver: deskd's `trace.start` / `watch` (PROTOCOL.md, "Measuring") and,
  only when asked, `listen.start {engine: "pcm"}` for the voice-activity
  `speech_end` mark. deskd's trace excludes deskd's own events, so it cannot time
  the pilot; it is the second signal for external runs.

StubDeskd implements just enough of PROTOCOL.md over a Unix socket for tests.
"""
import itertools
import json
import os
import socket
import subprocess
import threading
import time
from pathlib import Path

from checks import BENCHKIT

# Processes whose synthetic events are a person at a distance, not an assistant.
HUMAN_PROXIES = {"screensharingd", "ScreensharingAgent", "Screen Sharing", "ARDAgent", "SSInvitationAgent",
                 "AppleVNCServer", "RemoteManagement"}


class Timeline:
    def __init__(self):
        self.lock = threading.Lock()
        self.events = []
        self.cursor = 0

    def add(self, ev):
        ev.setdefault("ts", time.time())
        with self.lock:
            self.events.append(ev)

    def since(self, t0):
        with self.lock:
            return [e for e in self.events if e.get("ts", 0) >= t0]

    def take_new(self):
        with self.lock:
            out = self.events[self.cursor:]
            self.cursor = len(self.events)
            return out

    def mark(self, kind, method="", **kw):
        ev = dict(kw, src="harness", event="mark", kind=kind, method=method, ts=kw.get("ts") or time.time())
        self.add(ev)
        return ev["ts"]


class KitObserver:
    def __init__(self, timeline, screen=True, benchkit=BENCHKIT):
        self.tl = timeline
        self.screen = screen
        self.benchkit = benchkit
        self.proc = None
        self.started = threading.Event()
        self.info = {}

    def start(self):
        args = [str(self.benchkit), "watch", "--trace", "--moves"] + (["--screen"] if self.screen else [])
        self.proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        threading.Thread(target=self._read, daemon=True).start()
        self.started.wait(3)
        return self

    def _read(self):
        for line in self.proc.stdout:
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            ev["src"] = "kit"
            if ev.get("event") in ("watch_started", "trace_started", "screen_started", "trace_error", "screen_error"):
                self.info[ev["event"]] = ev
                if ev["event"] in ("trace_started", "trace_error"):
                    self.started.set()
            self.tl.add(ev)

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.stdin.close()
            try:
                self.proc.wait(2)
            except subprocess.TimeoutExpired:
                self.proc.kill()


class DeskdClient:
    """Minimal PROTOCOL.md client over a Unix socket or a spawned stdio helper."""

    def __init__(self, socket_path=None, argv=None, on_event=None):
        self.ids = itertools.count(1)
        self.pending = {}
        self.lock = threading.Lock()
        self.on_event = on_event or (lambda ev: None)
        self.proc = None
        if socket_path:
            self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.sock.connect(socket_path)
            self.rf = self.sock.makefile("r")
            self.wf = self.sock.makefile("w")
        else:
            self.proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            self.rf, self.wf = self.proc.stdout, self.proc.stdin
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.rf:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if "event" in msg:
                self.on_event(msg)
            elif "id" in msg:
                with self.lock:
                    slot = self.pending.get(msg["id"])
                if slot:
                    slot[1] = msg
                    slot[0].set()

    def call(self, method, params=None, timeout=5):
        i = next(self.ids)
        slot = [threading.Event(), None]
        with self.lock:
            self.pending[i] = slot
        self.wf.write(json.dumps({"id": i, "method": method, "params": params or {}}) + "\n")
        self.wf.flush()
        if not slot[0].wait(timeout):
            raise TimeoutError(method)
        msg = slot[1]
        if "error" in msg:
            raise RuntimeError(f"{method}: {msg['error'].get('code')} {msg['error'].get('message', '')}")
        return msg.get("result", {})

    def close(self):
        try:
            if self.proc:
                self.wf.close()
                self.proc.wait(2)
            else:
                self.sock.close()
        except Exception:
            pass


class DeskdObserver:
    def __init__(self, timeline, socket_path=None, argv=None, vad=False):
        self.tl = timeline
        self.vad = vad
        self.client = DeskdClient(socket_path, argv, on_event=self._event)
        self.hello = {}

    def _event(self, ev):
        ev = dict(ev, src="deskd")
        self.tl.add(ev)

    def start(self):
        self.hello = self.client.call("hello")
        self.client.call("trace.start", {"moves": True})
        try:
            self.client.call("watch", {"fps": 5, "change_threshold": 0.01})
        except RuntimeError:
            pass
        if self.vad:
            # Needs microphone permission, which the owner grants himself. Never called in tests.
            self.client.call("listen.start", {"engine": "pcm"})
        return self

    def inject(self, wav):
        return self.client.call("listen.inject", {"path": str(wav)}, timeout=15)

    def stop(self):
        for m in (["listen.stop"] if self.vad else []) + ["unwatch", "trace.stop"]:
            try:
                self.client.call(m, {}, timeout=2)
            except Exception:
                pass
        self.client.close()


class StubDeskd:
    """A fake deskd for tests: hello, trace.*, watch, listen.start/inject/stop, and `_emit` to inject events."""

    def __init__(self, path):
        self.path = str(path)
        self.clients = []
        self.srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        if os.path.exists(self.path):
            os.unlink(self.path)
        self.srv.bind(self.path)
        os.chmod(self.path, 0o600)
        self.srv.listen(4)
        self.calls = []
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                c, _ = self.srv.accept()
            except OSError:
                return
            f = c.makefile("rw")
            self.clients.append(f)
            threading.Thread(target=self._serve, args=(f,), daemon=True).start()

    def emit(self, event, **kw):
        line = json.dumps(dict(kw, event=event, ts=kw.get("ts", time.time()))) + "\n"
        for f in list(self.clients):
            try:
                f.write(line)
                f.flush()
            except OSError:
                pass

    def _serve(self, f):
        for line in f:
            req = json.loads(line)
            m, p = req["method"], req.get("params", {})
            self.calls.append(m)
            res = {"ok": True}
            if m == "hello":
                res = {"version": "stub", "pid": os.getpid(), "permissions": {"screen": "granted", "accessibility": "granted",
                       "post_events": "granted", "listen_events": "granted", "microphone": "unknown", "speech": "unknown"}}
            elif m == "trace.start":
                res = {"tracing": True}
            elif m == "listen.inject":
                def speak(path=p.get("path")):
                    self.emit("speech_start")
                    time.sleep(0.3)
                    self.emit("speech_end")
                threading.Thread(target=speak, daemon=True).start()
                res = {"ok": True}
            f.write(json.dumps({"id": req["id"], "result": res}) + "\n")
            f.flush()

    def close(self):
        self.srv.close()
        try:
            os.unlink(self.path)
        except OSError:
            pass
