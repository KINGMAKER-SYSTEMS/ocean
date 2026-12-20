"""The pilot's control socket (PILOT.md): newline-delimited JSON over a Unix
socket, several clients, every event to every client."""

import json
import os
import queue
import socket
import stat
import threading
from typing import Any, Dict, Optional

from .loop import Pilot, PilotError

MAX_LINE = 1 << 20   # one request line; a longer one closes the connection


class _Client(object):
    def __init__(self, conn: socket.socket):
        self.conn = conn
        self.q = queue.Queue(maxsize=5000)
        self.alive = True

    def send(self, obj: Dict[str, Any]):
        if not self.alive:
            return
        try:
            self.q.put_nowait(obj)
        except queue.Full:
            self.alive = False  # a stuck client is dropped rather than slowing the pilot


class ControlServer(object):
    def __init__(self, pilot: Pilot, path: str):
        self.pilot = pilot
        self.path = path
        self.sock = None
        self.clients = []
        self._lock = threading.Lock()
        self.stopped = threading.Event()

    def start(self) -> "ControlServer":
        d = os.path.dirname(self.path) or "."
        # Make the directory private only if we create it: an existing
        # directory (a shared one, or one the user chose) is left as it is.
        if not os.path.isdir(d):
            try:
                os.makedirs(d, mode=0o700)
                os.chmod(d, 0o700)
            except FileExistsError:
                pass
        try:
            st = os.lstat(self.path)
        except FileNotFoundError:
            st = None
        if st is not None:
            if not stat.S_ISSOCK(st.st_mode) or st.st_uid != os.getuid():
                raise RuntimeError("refusing to start: %s exists and is not a socket owned by this user; "
                                   "remove it or choose another --socket" % self.path)
            probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                probe.connect(self.path)
            except OSError:
                pass            # a stale socket of ours: nobody is listening
            else:
                raise RuntimeError("another pilot is already listening on %s" % self.path)
            finally:
                probe.close()
            os.unlink(self.path)
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old = os.umask(0o177)
        try:
            s.bind(self.path)
        finally:
            os.umask(old)
        os.chmod(self.path, 0o600)
        s.listen(16)
        self.sock = s
        self.pilot.subscribe(self._broadcast)
        threading.Thread(target=self._accept, name="pilot-accept", daemon=True).start()
        return self

    def close(self):
        self.stopped.set()
        self.pilot.unsubscribe(self._broadcast)
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
        with self._lock:
            cl = list(self.clients)
        for c in cl:
            c.alive = False
            try:
                c.conn.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        try:
            os.unlink(self.path)
        except OSError:
            pass

    def _broadcast(self, ev: Dict[str, Any]):
        with self._lock:
            cl = list(self.clients)
        for c in cl:
            c.send(ev)

    def _accept(self):
        while not self.stopped.is_set():
            try:
                conn, _ = self.sock.accept()
            except OSError:
                return
            c = _Client(conn)
            with self._lock:
                self.clients.append(c)
            threading.Thread(target=self._writer, args=(c,), daemon=True).start()
            threading.Thread(target=self._reader, args=(c,), daemon=True).start()

    def _writer(self, c: _Client):
        try:
            while c.alive:
                try:
                    obj = c.q.get(timeout=0.5)
                except queue.Empty:
                    continue
                c.conn.sendall((json.dumps(obj, ensure_ascii=False, default=str) + "\n").encode("utf-8"))
        except OSError:
            pass
        finally:
            c.alive = False

    def _reader(self, c: _Client):
        f = c.conn.makefile("rb")
        try:
            while True:
                line = f.readline(MAX_LINE + 1)
                if not line:
                    break
                if len(line) > MAX_LINE and not line.endswith(b"\n"):
                    break           # an over-long request line: drop the connection
                line = line.strip()
                if not line:
                    continue
                try:
                    req = json.loads(line.decode("utf-8", "replace"))
                except ValueError:
                    c.send({"id": None, "error": {"code": "bad_request", "message": "invalid JSON"}})
                    continue
                if not isinstance(req, dict):
                    continue
                rid = req.get("id")
                try:
                    result = self.handle(req.get("method"), req.get("params") or {})
                    c.send({"id": rid, "result": result})
                except PilotError as e:
                    c.send({"id": rid, "error": {"code": e.code, "message": e.message}})
                except Exception as e:
                    c.send({"id": rid, "error": {"code": "internal", "message": str(e)}})
                if req.get("method") == "shutdown":
                    threading.Timer(0.2, self._do_shutdown).start()
        except OSError:
            pass
        finally:
            c.alive = False
            with self._lock:
                if c in self.clients:
                    self.clients.remove(c)
            try:
                f.close()
            except OSError:
                pass
            try:
                c.conn.close()
            except OSError:
                pass

    def _do_shutdown(self):
        self.close()

    def handle(self, method: Optional[str], p: Dict[str, Any]) -> Any:
        pl = self.pilot
        if method == "say":
            return pl.say(p.get("text") or "", p.get("source") or "text", bool(p.get("fresh")))
        if method == "stop":
            return pl.stop("api")
        if method == "resume":
            return pl.resume()
        if method == "decide":
            return pl.decide(p.get("decision"), "api")
        if method == "status":
            return pl.status()
        if method == "history":
            return pl.history(p.get("task_id"), p.get("limit") or 200)
        if method == "tasks":
            return pl.tasks(p.get("limit") or 20)
        if method == "verdict":
            return pl.verdict(p.get("task_id"), p.get("ok"))
        if method == "continue":
            if not p.get("task_id"):
                raise PilotError("bad_request", "task_id is required")
            return pl.continue_task(p["task_id"], p.get("text") or "", p.get("source") or "text")
        if method == "shutdown":
            return {"ok": True}
        raise PilotError("bad_request", "unknown method %r" % method)


class ControlClient(object):
    """Small blocking client used by the CLI and tests."""

    def __init__(self, path: str, timeout: float = 10.0):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.settimeout(timeout)
        self.s.connect(path)
        self.timeout = timeout
        self.buf = b""
        self.n = 0
        self.events = []

    def _readline(self, timeout: Optional[float]) -> Optional[bytes]:
        import time as _t
        deadline = None if timeout is None else _t.monotonic() + timeout
        while b"\n" not in self.buf:
            rem = None if deadline is None else max(0.0, deadline - _t.monotonic())
            if rem is not None and rem <= 0:
                return None
            self.s.settimeout(rem)
            try:
                chunk = self.s.recv(65536)
            except socket.timeout:
                return None
            if not chunk:
                raise ConnectionError("pilot closed the connection")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return line

    def request(self, method: str, params: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        self.n += 1
        rid = self.n
        self.s.settimeout(self.timeout)
        self.s.sendall((json.dumps({"id": rid, "method": method, "params": params or {}}) + "\n").encode())
        while True:
            line = self._readline(self.timeout)
            if line is None:
                raise TimeoutError("no reply to %s" % method)
            if not line.strip():
                continue
            msg = json.loads(line)
            if "event" in msg and "id" not in msg:
                self.events.append(msg)
                continue
            if msg.get("id") == rid:
                return msg

    def next_event(self, timeout: Optional[float] = None) -> Optional[Dict[str, Any]]:
        if self.events:
            return self.events.pop(0)
        while True:
            line = self._readline(timeout)
            if line is None:
                return None
            if not line.strip():
                continue
            msg = json.loads(line)
            if "event" in msg:
                return msg

    def close(self):
        try:
            self.s.close()
        except OSError:
            pass
