"""Client for the `deskd` helper (PROTOCOL.md).

Newline-delimited JSON over the helper's stdio (we spawn it) or over its Unix
socket. Requests are correlated by id; events are dispatched to listeners on
the reader thread (listeners must be quick and must not call back into the
client synchronously)."""

import itertools
import json
import os
import socket
import subprocess
import threading
import time
from typing import Any, Callable, Dict, List, Optional

INPUT_METHODS = frozenset([
    "move", "click", "drag", "scroll", "key", "type",
    "ax_press", "menu_press", "ax_set_value", "ax_focus", "ax_select_text", "activate", "open",
])


class DeskdError(Exception):
    code = "error"

    def __init__(self, message: str = "", code: Optional[str] = None, method: str = ""):
        super().__init__(message or (code or self.code))
        if code:
            self.code = code
        self.message = message
        self.method = method


class UserActive(DeskdError):
    code = "user_active"


class Stopped(DeskdError):
    code = "stopped"


class SecureInput(DeskdError):
    code = "secure_input"


class NotFound(DeskdError):
    code = "not_found"


class NotPermitted(DeskdError):
    code = "not_permitted"


class BadRequest(DeskdError):
    code = "bad_request"


class DeskdTimeout(DeskdError):
    code = "timeout"


class DeskdGone(DeskdError):
    code = "gone"


class SystemPrompt(DeskdError):
    """A macOS permission or password prompt is on screen; every input method
    refuses until the person answers it."""
    code = "system_prompt"


ERROR_TYPES = {c.code: c for c in (UserActive, Stopped, SecureInput, NotFound,
                                    NotPermitted, BadRequest, DeskdGone, SystemPrompt)}


def error_from(code: str, message: str, method: str = "") -> DeskdError:
    cls = ERROR_TYPES.get(code, DeskdError)
    return cls(message, code=code, method=method)


class _Pending(object):
    __slots__ = ("event", "response", "method", "t0")

    def __init__(self, method: str):
        self.event = threading.Event()
        self.response = None  # type: Optional[Dict[str, Any]]
        self.method = method
        self.t0 = time.monotonic()


class DeskdClient(object):
    def __init__(self, argv: Optional[List[str]] = None, socket_path: Optional[str] = None,
                 default_timeout: float = 10.0, stderr=None):
        if not argv and not socket_path:
            raise ValueError("deskd: need a helper binary or a socket path")
        self.argv = argv
        self.socket_path = socket_path
        self.default_timeout = default_timeout
        self._stderr = stderr
        self._ids = itertools.count(1)
        self._pending = {}  # type: Dict[Any, _Pending]
        self._plock = threading.Lock()
        self._wlock = threading.Lock()
        self._listeners = []  # type: List[Callable[[Dict[str, Any]], None]]
        self._proc = None
        self._sock = None
        self._rfile = None
        self._wfile = None
        self._reader = None
        self.closed = threading.Event()
        # Accounting used for timing breakdowns: total seconds spent waiting in
        # call() and the number of calls, per thread-agnostic counters.
        self.call_seconds = 0.0
        self.calls = 0
        self.last_input_sent = 0.0   # monotonic time of the last input request written
        self.sent_log = []           # type: List[tuple]  (monotonic, method) for input methods

    # ---- lifecycle -------------------------------------------------------
    def start(self) -> "DeskdClient":
        if self.socket_path:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(self.socket_path)
            self._sock = s
            self._rfile = s.makefile("rb")
            self._wfile = s.makefile("wb")
        else:
            self._proc = subprocess.Popen(
                self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=self._stderr if self._stderr is not None else subprocess.DEVNULL,
                close_fds=True)
            self._rfile = self._proc.stdout
            self._wfile = self._proc.stdin
        self._reader = threading.Thread(target=self._read_loop, name="deskd-reader", daemon=True)
        self._reader.start()
        return self

    def close(self, timeout: float = 2.0) -> None:
        if self.closed.is_set() and self._proc is None and self._sock is None:
            return
        try:
            with self._wlock:
                if self._wfile:
                    self._wfile.close()  # EOF on stdin: the helper exits
        except Exception:
            pass
        if self._sock is not None:
            try:
                self._sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None
        if self._proc is not None:
            try:
                self._proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                self._proc.kill()
                self._proc.wait(timeout=timeout)
            self._proc = None
        if self._reader is not None:
            self._reader.join(timeout=timeout)
        self.closed.set()

    # ---- events ----------------------------------------------------------
    def add_listener(self, fn: Callable[[Dict[str, Any]], None]) -> None:
        self._listeners.append(fn)

    def remove_listener(self, fn) -> None:
        try:
            self._listeners.remove(fn)
        except ValueError:
            pass

    # ---- requests --------------------------------------------------------
    def _write(self, obj: Dict[str, Any]) -> None:
        data = (json.dumps(obj, separators=(",", ":"), ensure_ascii=False) + "\n").encode("utf-8")
        with self._wlock:
            if self._wfile is None or self.closed.is_set():
                raise DeskdGone("helper connection closed", method=obj.get("method", ""))
            try:
                self._wfile.write(data)
                self._wfile.flush()
            except (BrokenPipeError, OSError, ValueError) as e:
                raise DeskdGone("helper write failed: %s" % e, method=obj.get("method", ""))

    def call(self, method: str, params: Optional[Dict[str, Any]] = None,
             timeout: Optional[float] = None) -> Any:
        rid = next(self._ids)
        p = _Pending(method)
        with self._plock:
            self._pending[rid] = p
        try:
            if method in INPUT_METHODS:
                self.last_input_sent = time.monotonic()
                self.sent_log.append((self.last_input_sent, method))
                if len(self.sent_log) > 2000:
                    del self.sent_log[:1000]
            self._write({"id": rid, "method": method, "params": params or {}})
            t = self.default_timeout if timeout is None else timeout
            if not p.event.wait(t):
                raise DeskdTimeout("%s: no reply within %.1fs" % (method, t), method=method)
        finally:
            with self._plock:
                self._pending.pop(rid, None)
            self.call_seconds += time.monotonic() - p.t0
            self.calls += 1
        resp = p.response or {}
        if "error" in resp:
            err = resp["error"] or {}
            raise error_from(str(err.get("code", "error")), str(err.get("message", "")), method)
        return resp.get("result")

    def notify(self, method: str, params: Optional[Dict[str, Any]] = None) -> None:
        """Fire and forget: send a request and ignore its reply. Never raises.
        Used for best-effort overlay updates."""
        rid = "n%d" % next(self._ids)
        try:
            self._write({"id": rid, "method": method, "params": params or {}})
        except Exception:
            pass

    # ---- reader ----------------------------------------------------------
    def _read_loop(self) -> None:
        f = self._rfile
        try:
            while True:
                line = f.readline()
                if not line:
                    break
                line = line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line.decode("utf-8", "replace"))
                except ValueError:
                    continue
                if not isinstance(msg, dict):
                    continue
                if "event" in msg and "id" not in msg:
                    for fn in list(self._listeners):
                        try:
                            fn(msg)
                        except Exception:
                            pass
                    continue
                rid = msg.get("id")
                with self._plock:
                    p = self._pending.get(rid)
                if p is not None:
                    p.response = msg
                    p.event.set()
        except (OSError, ValueError):
            pass
        finally:
            self.closed.set()
            with self._plock:
                pend = list(self._pending.values())
            for p in pend:
                p.response = {"error": {"code": "gone", "message": "helper exited"}}
                p.event.set()
            for fn in list(self._listeners):
                try:
                    fn({"event": "_deskd_gone", "ts": time.time()})
                except Exception:
                    pass
