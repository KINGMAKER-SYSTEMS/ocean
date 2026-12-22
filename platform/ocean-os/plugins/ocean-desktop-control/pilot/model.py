"""OpenAI-compatible chat client with incremental action parsing.

`/v1/chat/completions` with ``stream: true`` over http.client. The response is
parsed as it arrives: each element of the top-level ``actions`` array is handed
back the moment its closing brace arrives, and the stream is cancelled as soon
as the top-level object is complete. Every call records time to first token
and total time."""

import base64
import http.client
import json
import re
import socket
import threading
import time
from typing import Any, Dict, Generator, List, Optional, Tuple
from urllib.parse import urlsplit


class ModelError(Exception):
    kind = "error"


class ModelTimeout(ModelError):
    """The model did not produce a token in time. The connection may be fine."""
    kind = "timeout"


class ModelUnavailable(ModelError):
    """Could not connect at all (refused, unreachable, DNS)."""
    kind = "unavailable"


class ModelCancelled(ModelError):
    kind = "cancelled"


def image_part(b64: str, mime: str = "image/jpeg") -> Dict[str, Any]:
    return {"type": "image_url", "image_url": {"url": "data:%s;base64,%s" % (mime, b64)}}


def b64_of_file(path: str) -> str:
    with open(path, "rb") as fh:
        return base64.b64encode(fh.read()).decode("ascii")


# ---------------------------------------------------------------------------
# incremental scanner
# ---------------------------------------------------------------------------

_KEY_BEFORE = re.compile(r'"([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*$')
_SAY_RE = re.compile(r'"say"\s*:\s*"((?:[^"\\]|\\.)*)"')


class ActionScanner(object):
    """Feed streamed text; get back completed actions as soon as they close.

    Events returned by feed():
      ("say", str)       the top-level "say" value, once complete
      ("action", dict)   one element of the top-level "actions" array
      ("top", dict)      the whole top-level object (end of useful output)
    Text inside <think>...</think> is ignored."""

    def __init__(self):
        self.raw = ""
        self.vis = ""
        self.pos = 0
        self._reset_scan()
        self.say_sent = False
        self.actions_emitted = 0

    def _reset_scan(self):
        self.in_str = False
        self.esc = False
        self.stack = []        # list of [char, start_index, is_actions_array]
        self.top_start = -1

    def _visible(self) -> str:
        r = self.raw
        out = []
        i = 0
        while True:
            j = r.find("<think>", i)
            if j < 0:
                out.append(r[i:])
                break
            out.append(r[i:j])
            k = r.find("</think>", j)
            if k < 0:
                break
            i = k + len("</think>")
        return "".join(out)

    def feed(self, text: str) -> List[Tuple[str, Any]]:
        self.raw += text
        vis = self._visible()
        if not vis.startswith(self.vis):
            # the visible prefix changed (a think block closed): rescan
            self.pos = 0
            self._reset_scan()
        self.vis = vis
        events = []  # type: List[Tuple[str, Any]]
        s = vis
        i = self.pos
        n = len(s)
        while i < n:
            c = s[i]
            if self.in_str:
                if self.esc:
                    self.esc = False
                elif c == "\\":
                    self.esc = True
                elif c == '"':
                    self.in_str = False
                    if (not self.say_sent and len(self.stack) == 1 and self.top_start >= 0):
                        m = _SAY_RE.search(s, self.top_start, i + 1)
                        if m and m.end() == i + 1:
                            try:
                                events.append(("say", json.loads('"%s"' % m.group(1))))
                                self.say_sent = True
                            except ValueError:
                                pass
                i += 1
                continue
            if c == '"':
                if self.stack:
                    self.in_str = True
            elif c in "{[":
                if not self.stack:
                    # only a reply that IS a JSON object counts: one that starts
                    # with "{" (after whitespace and an optional code fence).
                    # JSON inside prose is text, never an action.
                    if c == "{" and _only_fence(s[:i]):
                        self.top_start = i
                        self.stack.append([c, i, False])
                else:
                    is_actions = False
                    if c == "[" and len(self.stack) == 1 and self.stack[0][0] == "{":
                        m = _KEY_BEFORE.search(s, self.stack[0][1], i)
                        is_actions = bool(m and m.group(1) == "actions")
                    self.stack.append([c, i, is_actions])
            elif c in "}]":
                if self.stack:
                    kind, start, _ = self.stack.pop()
                    if c == "}" and kind == "{":
                        if not self.stack:
                            frag = s[start:i + 1]
                            try:
                                obj = json.loads(frag)
                            except ValueError:
                                obj = None
                            if isinstance(obj, dict) and _looks_like_reply(obj):
                                events.append(("top", obj))
                                self.pos = i + 1
                                return events
                            # not ours: no later "{" can start a reply
                            self._reset_scan()
                        elif len(self.stack) == 2 and self.stack[1][2]:
                            try:
                                obj = json.loads(s[start:i + 1])
                            except ValueError:
                                obj = None
                            if isinstance(obj, dict):
                                self.actions_emitted += 1
                                events.append(("action", obj))
            i += 1
        self.pos = i
        return events


class LineScanner(object):
    """The short reply format, read as it streams. Feed the visible text so
    far; each finished line is either a line of commands, which ends the reply
    (("action", dict) per command, then ("top", {"actions": [...]})), or prose,
    whose first line is passed on once as ("say", str). A last line with no
    newline is left for the caller, which parses the whole text at the end."""

    def __init__(self):
        self.pos = 0
        self.said = False
        self.prose = []  # type: List[str]   # finished lines that were not commands

    def feed(self, vis: str, said: bool = False) -> List[Tuple[str, Any]]:
        from .actions import parse_command_line, InvalidAction, prose_done, done_from_prose
        events = []  # type: List[Tuple[str, Any]]
        while True:
            nl = vis.find("\n", self.pos)
            if nl < 0:
                return events
            line = vis[self.pos:nl].strip()
            self.pos = nl + 1
            if not line or line.startswith("```"):
                continue
            try:
                acts = parse_command_line(line)
            except InvalidAction:
                # "# Goal Achieved" and then more prose: the planner is
                # writing a report instead of the done command. One line is
                # let through first, in case that line is the command.
                was_done = any(prose_done(p) for p in self.prose)
                self.prose.append(line)
                if was_done and line[0] not in "{[":
                    a = done_from_prose(self.prose)
                    return events + [("action", a), ("top", {"actions": [a]})]
                if not self.said and not said and line[0] not in "{[":
                    self.said = True
                    events.append(("say", line[:200]))
                continue
            for a in acts:
                events.append(("action", a))
            events.append(("top", {"actions": acts}))
            return events


_FENCE_PREFIX = re.compile(r"^\s*(```[A-Za-z0-9_-]*[ \t]*\n)?\s*$")


def _only_fence(prefix: str) -> bool:
    return bool(_FENCE_PREFIX.match(prefix))


def _looks_like_reply(obj: Dict[str, Any]) -> bool:
    return any(k in obj for k in ("actions", "do", "action", "say", "mode", "goal"))


# ---------------------------------------------------------------------------
# HTTP client
# ---------------------------------------------------------------------------

SPARE_S = 25.0      # an idle connection older than this may have been dropped by the server


class ModelCall(object):
    """Stats and cancellation handle for one request."""

    def __init__(self):
        self.t0 = time.monotonic()
        self.ttft_ms = None   # type: Optional[float]
        self.total_ms = None  # type: Optional[float]
        self.text = ""
        self.cancelled = False
        self.error = None     # type: Optional[str]
        self._conn = None
        self._lock = threading.Lock()

    def cancel(self):
        with self._lock:
            self.cancelled = True
            conn = self._conn
        if conn is not None and getattr(conn, "sock", None) is not None:
            try:
                conn.sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def stats(self) -> Dict[str, Any]:
        return {"ttft_ms": _r(self.ttft_ms), "total_ms": _r(self.total_ms),
                "cancelled": self.cancelled, "error": self.error, "chars": len(self.text)}


def _r(v):
    return None if v is None else round(v, 1)


def _extra_body() -> Dict[str, Any]:
    import os
    raw = os.environ.get("DESKTOP_PILOT_MODEL_EXTRA")
    if raw is None:
        return {"reasoning_effort": "none"}
    try:
        extra = json.loads(raw)
    except ValueError:
        return {}
    return extra if isinstance(extra, dict) else {}


class ModelClient(object):
    def __init__(self, url: str, model: Optional[str] = None, api_key: Optional[str] = None,
                 timeout_s: float = 20.0, total_timeout_s: float = 60.0, max_tokens: int = 500):
        if not url:
            raise ValueError("model url is required")
        parts = urlsplit(url if "://" in url else "http://" + url)
        self.scheme = parts.scheme or "http"
        self.host = parts.hostname or "127.0.0.1"
        self.port = parts.port or (443 if self.scheme == "https" else 80)
        path = (parts.path or "").rstrip("/")
        if path.endswith("/chat/completions"):
            path = path[: -len("/chat/completions")]
        if not path.endswith("/v1"):
            path = path + "/v1"
        self.base_path = path
        self.model = model
        self.api_key = api_key
        self.timeout_s = timeout_s
        self.total_timeout_s = total_timeout_s
        self.max_tokens = max_tokens
        self.url = url
        self._spare = None      # an open connection for the next request, and when it was opened
        self._spare_lock = threading.Lock()

    def _conn(self, timeout: float):
        if self.scheme == "https":
            return http.client.HTTPSConnection(self.host, self.port, timeout=timeout)
        return http.client.HTTPConnection(self.host, self.port, timeout=timeout)

    def _open_spare(self) -> None:
        """Have the next request's connection open before it is needed. Measured on a hosted model with
        small requests: 208 ms each at the median, 153 ms with this. Nothing is sent on it."""
        if self.scheme != "https":
            return

        def work():
            c = self._conn(self.timeout_s)
            try:
                c.connect()
            except (OSError, http.client.HTTPException):
                return
            with self._spare_lock:
                old, self._spare = self._spare, (c, time.monotonic())
            if old is not None:
                old[0].close()

        threading.Thread(target=work, name="model-connect", daemon=True).start()

    def _take_spare(self):
        with self._spare_lock:
            spare, self._spare = self._spare, None
        if spare is None:
            return None
        if time.monotonic() - spare[1] > SPARE_S:
            spare[0].close()
            return None
        return spare[0]

    def _headers(self) -> Dict[str, str]:
        h = {"Content-Type": "application/json", "Accept": "text/event-stream"}
        if self.api_key:
            h["Authorization"] = "Bearer " + self.api_key
        return h

    def resolve_model(self) -> str:
        if self.model:
            return self.model
        conn = self._conn(self.timeout_s)
        try:
            conn.request("GET", self.base_path + "/models", headers=self._headers())
            resp = conn.getresponse()
            body = json.loads(resp.read().decode("utf-8", "replace") or "{}")
            data = body.get("data") or body.get("models") or []
            if data:
                first = data[0]
                self.model = first.get("id") or first.get("name") if isinstance(first, dict) else str(first)
        except (OSError, ValueError, http.client.HTTPException):
            pass
        finally:
            conn.close()
        return self.model or "default"

    def stream(self, messages: List[Dict[str, Any]], call: ModelCall,
               max_tokens: Optional[int] = None,
               extra: Optional[Dict[str, Any]] = None) -> Generator[str, None, None]:
        """Yield content deltas. Raises ModelTimeout / ModelUnavailable /
        ModelError / ModelCancelled."""
        body = {"model": self.model or "default", "messages": messages, "stream": True,
                "temperature": 0, "max_tokens": max_tokens or self.max_tokens}
        # Reasoning models spend seconds thinking before the first visible
        # token. A step here is a small, grounded choice, so it is switched off
        # by default; DESKTOP_PILOT_MODEL_EXTRA (a JSON object merged into the
        # request) overrides it per deployment.
        body.update(_extra_body())
        for k, v in (extra or {}).items():   # per-call override; None removes a field
            if v is None:
                body.pop(k, None)
            else:
                body[k] = v
        spare = self._take_spare()
        conn = spare or self._conn(self.timeout_s)
        with call._lock:
            call._conn = conn
            if call.cancelled:
                conn.close()
                raise ModelCancelled("cancelled before start")
        deadline = call.t0 + self.total_timeout_s
        payload_out = json.dumps(body).encode("utf-8")
        try:
            try:
                try:
                    conn.request("POST", self.base_path + "/chat/completions", body=payload_out, headers=self._headers())
                    resp = conn.getresponse()
                except socket.timeout:
                    raise
                except (OSError, http.client.HTTPException):
                    if spare is None or call.cancelled:
                        raise
                    conn.close()            # the server had dropped the waiting connection: once more on a new one
                    conn = self._conn(self.timeout_s)
                    with call._lock:
                        call._conn = conn
                    conn.request("POST", self.base_path + "/chat/completions", body=payload_out, headers=self._headers())
                    resp = conn.getresponse()
            except socket.timeout:
                raise ModelTimeout("no response within %.1fs" % self.timeout_s)
            except (ConnectionRefusedError, socket.gaierror) as e:
                raise ModelUnavailable(str(e))
            except OSError as e:
                if call.cancelled:
                    raise ModelCancelled("cancelled")
                raise ModelUnavailable(str(e))
            if resp.status != 200:
                txt = resp.read(2000).decode("utf-8", "replace")
                raise ModelError("HTTP %d: %s" % (resp.status, txt[:300]))
            ctype = resp.getheader("Content-Type", "") or ""
            if "event-stream" not in ctype:
                # server ignored stream=true: a whole JSON body
                raw = resp.read().decode("utf-8", "replace")
                try:
                    j = json.loads(raw)
                    content = j["choices"][0]["message"].get("content") or ""
                except (ValueError, KeyError, IndexError, TypeError):
                    content = raw
                if call.ttft_ms is None:
                    call.ttft_ms = (time.monotonic() - call.t0) * 1000
                call.text += content
                yield content
                return
            while True:
                if call.cancelled:
                    raise ModelCancelled("cancelled")
                if time.monotonic() > deadline:
                    raise ModelTimeout("total time over %.1fs" % self.total_timeout_s)
                try:
                    line = resp.readline()
                except socket.timeout:
                    raise ModelTimeout("no token within %.1fs" % self.timeout_s)
                except (OSError, ValueError, http.client.HTTPException) as e:
                    if call.cancelled:
                        raise ModelCancelled("cancelled")
                    raise ModelError("stream broke: %s" % e)
                if not line:
                    break
                line = line.strip()
                if not line.startswith(b"data:"):
                    continue
                payload = line[5:].strip()
                if payload == b"[DONE]":
                    break
                try:
                    ev = json.loads(payload.decode("utf-8", "replace"))
                except ValueError:
                    continue
                try:
                    choice = ev["choices"][0]
                except (KeyError, IndexError, TypeError):
                    continue
                delta = choice.get("delta") or choice.get("message") or {}
                piece = delta.get("content") or ""
                if not piece and isinstance(choice.get("text"), str):
                    piece = choice["text"]
                if piece:
                    if call.ttft_ms is None:
                        call.ttft_ms = (time.monotonic() - call.t0) * 1000
                    call.text += piece
                    yield piece
        finally:
            call.total_ms = (time.monotonic() - call.t0) * 1000
            try:
                conn.close()
            except Exception:
                pass
            self._open_spare()

    def stream_reply(self, messages: List[Dict[str, Any]], call: ModelCall,
                     max_tokens: Optional[int] = None,
                     extra: Optional[Dict[str, Any]] = None,
                     prose_limit: Optional[int] = None) -> Generator[Tuple[str, Any], None, None]:
        """Yield scanner events (say / action / top) as soon as each is complete,
        then ("end", full_text). Stops reading as soon as the top-level object
        closes; the connection is closed on exit (also when the consumer stops
        early), which cancels generation on servers that watch for it. With
        `prose_limit`, also stops once that many finished lines were prose
        with no command among them: such a reply is a report, and on a slow
        host waiting for the rest of it costs a minute."""
        sc = ActionScanner()
        lines = LineScanner()
        gen = self.stream(messages, call, max_tokens, extra)
        try:
            for piece in gen:
                for ev in sc.feed(piece):
                    yield ev
                    if ev[0] == "top":
                        call.total_ms = (time.monotonic() - call.t0) * 1000
                        yield ("end", call.text)
                        return
                # The short format: a finished line of commands ends the reply.
                # Skipped once a JSON object has opened, which the scanner owns.
                if sc.top_start < 0 and not sc.actions_emitted:
                    for ev in lines.feed(sc.vis, said=sc.say_sent):
                        yield ev
                        if ev[0] == "top":
                            call.total_ms = (time.monotonic() - call.t0) * 1000
                            yield ("end", call.text)
                            return
                    if prose_limit and len(lines.prose) >= prose_limit:
                        call.total_ms = (time.monotonic() - call.t0) * 1000
                        break
            yield ("end", call.text)
        finally:
            gen.close()

    def complete_text(self, messages: List[Dict[str, Any]], max_tokens: int = 200,
                      call: Optional[ModelCall] = None) -> Tuple[str, ModelCall]:
        call = call or ModelCall()
        for _ in self.stream(messages, call, max_tokens):
            pass
        return call.text, call
