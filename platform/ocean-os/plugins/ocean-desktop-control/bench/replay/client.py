"""One streamed chat call with the timings the scorecard needs.

Reads the whole stream (to get total time and the server's token count) but
notes the moment the pilot would have started acting: when the first
runnable command line (or the pilot's JSON reply object) had fully streamed.
The pilot's own scanners decide that, so this matches what the loop does.
Reasoning arrives as `reasoning` / `reasoning_content` deltas and is kept
apart from the visible text."""

import http.client
import json
import socket
import time
from typing import Any, Dict, List, Optional
from urllib.parse import urlsplit

from pilot.actions import split_reply
from pilot.model import ActionScanner, LineScanner


class CallFailed(Exception):
    def __init__(self, kind: str, msg: str):
        Exception.__init__(self, msg)
        self.kind = kind   # "timeout" | "unavailable" | "http" | "error"


def _endpoint(url: str):
    parts = urlsplit(url if "://" in url else "http://" + url)
    path = (parts.path or "").rstrip("/")
    if path.endswith("/chat/completions"):
        path = path[: -len("/chat/completions")]
    if not path.endswith("/v1"):
        path += "/v1"
    scheme = parts.scheme or "http"
    port = parts.port or (443 if scheme == "https" else 80)
    return scheme, parts.hostname or "127.0.0.1", port, path + "/chat/completions"


def _ms(t0: float, t: Optional[float]) -> Optional[float]:
    return None if t is None else round((t - t0) * 1000, 1)


def chat(url: str, model: str, messages: List[Dict[str, Any]], max_tokens: int,
         reasoning_effort: Optional[str], timeout_s: float = 90.0,
         temperature: float = 0.0) -> Dict[str, Any]:
    """Stream one completion. Returns text, reasoning, timings (ms from send),
    usage and the raw actions the pilot would run (None if the stream never
    produced a command line). Raises CallFailed."""
    scheme, host, port, path = _endpoint(url)
    body = {"model": model, "messages": messages, "stream": True, "temperature": temperature,
            "max_tokens": max_tokens, "stream_options": {"include_usage": True}}
    if reasoning_effort is not None:
        body["reasoning_effort"] = reasoning_effort
    conn_cls = http.client.HTTPSConnection if scheme == "https" else http.client.HTTPConnection
    conn = conn_cls(host, port, timeout=timeout_s)
    t0 = time.monotonic()
    deadline = t0 + timeout_s
    t_first = t_content = t_cmd = None
    text, reasoning = "", ""
    usage = None
    finish = None
    raw_actions = None   # type: Optional[List[Dict[str, Any]]]
    sc, ls = ActionScanner(), LineScanner()
    try:
        try:
            conn.request("POST", path, body=json.dumps(body).encode("utf-8"),
                         headers={"Content-Type": "application/json",
                                  "Accept": "text/event-stream"})
            resp = conn.getresponse()
        except socket.timeout:
            raise CallFailed("timeout", "no response within %.0fs" % timeout_s)
        except OSError as e:
            raise CallFailed("unavailable", str(e))
        if resp.status != 200:
            raise CallFailed("http", "HTTP %d: %s" % (resp.status, resp.read(300).decode("utf-8", "replace")))
        while True:
            if time.monotonic() > deadline:
                raise CallFailed("timeout", "total time over %.0fs" % timeout_s)
            try:
                line = resp.readline()
            except socket.timeout:
                raise CallFailed("timeout", "no data within %.0fs" % timeout_s)
            except (OSError, http.client.HTTPException) as e:
                raise CallFailed("error", "stream broke: %s" % e)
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
            if isinstance(ev.get("usage"), dict):
                usage = ev["usage"]
            choices = ev.get("choices") or []
            if not choices:
                continue
            ch = choices[0]
            finish = ch.get("finish_reason") or finish
            delta = ch.get("delta") or {}
            r = delta.get("reasoning") or delta.get("reasoning_content") or ""
            c = delta.get("content") or ""
            now = time.monotonic()
            if (r or c) and t_first is None:
                t_first = now
            reasoning += r
            if not c:
                continue
            if t_content is None:
                t_content = now
            text += c
            if raw_actions is not None:
                continue
            # the pilot's stream_reply logic: JSON object first, else a finished line
            for kind, val in sc.feed(c):
                if kind == "top":
                    _, acts = split_reply(val)
                    raw_actions, t_cmd = acts, now
                    break
            if raw_actions is None and sc.top_start < 0 and not sc.actions_emitted:
                for kind, val in ls.feed(sc.vis, said=sc.say_sent):
                    if kind == "top":
                        raw_actions, t_cmd = list(val["actions"]), now
                        break
    finally:
        t_end = time.monotonic()
        try:
            conn.close()
        except Exception:
            pass
    return {"text": text, "reasoning": reasoning, "raw_actions": raw_actions,
            "ttft_ms": _ms(t0, t_first), "ttft_content_ms": _ms(t0, t_content),
            "command_ms": _ms(t0, t_cmd), "total_ms": _ms(t0, t_end),
            "usage": usage, "finish_reason": finish}
