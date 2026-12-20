#!/usr/bin/env python3
"""Ocean plugin: hand goals to the local desktop assistant and follow them.

A thin client of the pilot control socket described in PILOT.md. It never
touches the screen, never calls a model provider, and offers no way to approve
a review, clear the stop latch, or change the pilot's configuration: those
belong to the person at the screen.
"""

from __future__ import annotations

import json
import os
import re
import select
import socket
import sys
import threading
import time
from pathlib import Path
from typing import Any, Callable

PLUGIN_NAME = "ocean-desktop-control"
SOCKET_ENV = "DESKTOP_PILOT_SOCKET"
DEFAULT_SOCKET = "~/.local/state/ocean/desktop-control/pilot.sock"
# PILOT.md: start it with `python3 -m pilot serve` from the plugin directory,
# which is the directory this script runs from (the checkout or an install).
PILOT_START_COMMAND = "python3 -m pilot serve"
PLUGIN_DIR = Path(__file__).resolve().parent
# Every utterance this plugin sends is tagged as coming from an agent. PILOT.md
# never takes "agent" text as an answer to a review and refuses it while stopped.
SAY_SOURCE = "agent"

CONNECT_TIMEOUT_S = 1.0
CALL_TIMEOUT_S = 2.0  # one short request/response (status, stop, history, ...)
DEFAULT_WAIT_S = 20.0
MAX_WAIT_S = 25
GRACE_S = 2.0  # never block past wait_s + GRACE_S
MAX_TEXT_CHARS = 2000
MAX_LINE_BYTES = 1_000_000  # a longer pilot line is dropped, not buffered forever
MAX_RESULT_CHARS = 6000
MAX_HISTORY_ENTRIES = 50
MAX_TASK_ROWS = 50
MAX_CALLS_IN_FLIGHT = 8  # more than this at once is a caller bug; refuse instead of piling up threads

# `listening` is idle with the microphone open: a resting state, not busy.
BUSY_STATES = {"thinking", "acting", "paused", "review"}
ACTIVE_STATES = BUSY_STATES
HUMAN_ONLY = (
    "Approving a review and resuming after a stop are done only by the person at "
    "the screen; this plugin has no tool for either."
)

TOOLS: list[dict[str, Any]] = [
    {
        "name": "desktop_status",
        "description": "Read-only. Report whether the desktop assistant is running and what it is doing: state (idle, listening, thinking, acting, paused, review, stopped), the current task, its step count, any review card waiting on screen (title, detail, risk), and the last error. When a review is waiting, tell the user to look at the screen: only they can answer it.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "desktop_tasks",
        "description": "Read-only. List recent desktop assistant tasks, newest first: id, goal, state, outcome, steps, and duration. Use the id with desktop_history, desktop_wait, or desktop_task continue_task_id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "limit": {"type": "integer", "minimum": 1, "maximum": MAX_TASK_ROWS, "description": "Rows to return; default 10."}
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "desktop_history",
        "description": "Read-only. The step journal of one desktop assistant task: each step's action, target, risk tier, outcome, and timing, plus reviews, interruptions, errors, and the final result. Model prompts are never returned. Defaults to the current or most recent task.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {"type": "string", "minLength": 1, "maxLength": 200},
                "limit": {"type": "integer", "minimum": 1, "maximum": MAX_HISTORY_ENTRIES, "description": "Most recent entries to return; default 20."},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "desktop_wait",
        "description": "Read-only. Follow a desktop assistant task for up to wait_s seconds (default 20, max 25) and return its result, or an in-progress snapshot if it is still running. Returns early when the task finishes, stops, or opens a review card. Call again while it is in progress.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {"type": "string", "minLength": 1, "maxLength": 200},
                "wait_s": {"type": "number", "minimum": 0, "maximum": MAX_WAIT_S},
            },
            "required": ["task_id"],
            "additionalProperties": False,
        },
    },
    {
        "name": "desktop_task",
        "description": "Acts on the user's desktop. Give the desktop assistant a goal to carry out on this Mac, then follow it for up to wait_s seconds (default 20, max 25). Returns the result, or an in-progress snapshot with the task id to pass to desktop_wait. Pass continue_task_id to start a follow-up task that carries an earlier task's goal, steps, and outcome. Refuses while another task is running (use desktop_redirect) or after a stop. Consequential steps open a review card on screen that only the user can answer. " + HUMAN_ONLY,
        "inputSchema": {
            "type": "object",
            "properties": {
                "goal": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_CHARS, "description": "What the assistant should do, in plain words."},
                "wait_s": {"type": "number", "minimum": 0, "maximum": MAX_WAIT_S},
                "continue_task_id": {"type": "string", "minLength": 1, "maxLength": 200},
            },
            "required": ["goal"],
            "additionalProperties": False,
        },
    },
    {
        "name": "desktop_redirect",
        "description": "Acts on the user's desktop. Send a correction to the task that is running now, for example 'sort by name instead'. The assistant abandons the step in flight and replans. Refused when no task is running or after a stop, and while the assistant is paused (the person is using the machine or asked it to wait). Also refused while a review card is open: a correction at that point would cancel the action the person is looking at, so ask the person to answer the card at the screen instead. " + HUMAN_ONLY,
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_CHARS}
            },
            "required": ["text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "desktop_stop",
        "description": "Stop group, separate from acting. Stop the desktop assistant at once: cut speech, abandon the step in flight, and latch the stop. Returns immediately. Safe to allow on its own. After a stop, only the person at the screen can resume.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
]
TOOL_NAMES = [tool["name"] for tool in TOOLS]
READ_ONLY_TOOLS = {"desktop_status", "desktop_tasks", "desktop_history", "desktop_wait"}
ACTING_TOOLS = {"desktop_task", "desktop_redirect"}
STOP_TOOLS = {"desktop_stop"}


class InvalidArgs(Exception):
    """Arguments do not match the tool's input schema (JSON-RPC -32602)."""


class UnknownTool(Exception):
    """No such tool (JSON-RPC -32601)."""


class PilotUnavailable(Exception):
    """The pilot socket cannot be reached."""

    def __init__(self, kind: str, path: str, detail: str = "") -> None:
        super().__init__(detail or kind)
        self.kind = kind
        self.path = path


class PilotError(Exception):
    """The pilot answered a request with an error object."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


# --------------------------------------------------------------------------
# Small helpers


def socket_path() -> str:
    raw = os.environ.get(SOCKET_ENV) or DEFAULT_SOCKET
    return os.path.expanduser(raw)


def clip(value: Any, limit: int) -> str:
    text = "" if value is None else str(value)
    text = text.replace("\r", " ")
    return text if len(text) <= limit else text[: max(0, limit - 1)] + "\u2026"


def one_line(value: Any, limit: int) -> str:
    return clip(re.sub(r"\s+", " ", "" if value is None else str(value)).strip(), limit)


def render(lines: list[str], data: dict[str, Any]) -> str:
    """Human-readable text, then one compact JSON line; bounded in size."""
    payload = json.dumps(data, separators=(",", ":"), ensure_ascii=False, default=str)
    if len(payload) > MAX_RESULT_CHARS // 2:
        data = dict(data, truncated=True)
        # Journal entries keep the newest (the tail); task rows are newest first.
        for key, keep_tail in (("entries", True), ("tasks", False)):
            while isinstance(data.get(key), list) and data[key] and len(
                json.dumps(data, separators=(",", ":"), default=str)
            ) > MAX_RESULT_CHARS // 2:
                data[key] = data[key][1:] if keep_tail else data[key][:-1]
        payload = json.dumps(data, separators=(",", ":"), ensure_ascii=False, default=str)
        if len(payload) > MAX_RESULT_CHARS // 2:
            payload = json.dumps({"ok": data.get("ok"), "truncated": True}, separators=(",", ":"))
    text = "\n".join(lines)
    budget = MAX_RESULT_CHARS - len(payload) - 1
    return clip(text, budget) + "\n" + payload


def start_hint(plugin_dir: Path | None = None) -> str:
    """The pilot start command for wherever this script is running from.

    An install (install.sh) has the pilot package and, once built, the helper at
    bin/deskd; the pilot itself looks for the helper under native/.build or in
    DESKD_BIN, so an install passes DESKD_BIN explicitly.
    """
    here = plugin_dir or PLUGIN_DIR
    installed_helper = here / "bin" / "deskd"
    command = PILOT_START_COMMAND
    if installed_helper.is_file():
        command = f"DESKD_BIN={installed_helper} {command}"
    hint = f"cd {here} && {command}"
    if not (here / "pilot").is_dir():
        hint += " (the pilot package is missing here: reinstall with install.sh from the checkout)"
    return hint


def not_running(error: PilotUnavailable) -> str:
    reasons = {
        "missing": "no pilot socket at",
        "refused": "a stale pilot socket (nothing listening) at",
        "denied": "no permission to open the pilot socket at",
        "timeout": "no answer from the pilot socket at",
        "closed": "the pilot closed the connection at",
        "error": "could not reach the pilot socket at",
    }
    lines = [
        "The desktop assistant is not running ("
        + reasons.get(error.kind, reasons["error"])
        + f" {error.path}).",
        f"Ask the user to start it: {start_hint()}",
        f"Set {SOCKET_ENV} if it listens somewhere else.",
    ]
    return render(lines, {"ok": False, "pilot": "not_running", "reason": error.kind, "socket": error.path, "start": start_hint()})


def as_list(value: Any, *keys: str) -> list[Any]:
    if isinstance(value, list):
        return value
    if isinstance(value, dict):
        for key in keys:
            if isinstance(value.get(key), list):
                return value[key]
    return []


def target_label(target: Any) -> str:
    if isinstance(target, dict):
        for key in ("label", "title", "name", "text", "description", "role"):
            if target.get(key):
                return one_line(target[key], 80)
        return ""
    return one_line(target, 80) if target is not None else ""


def seconds(value: Any) -> float | None:
    """Accept unix seconds, unix milliseconds, or an ISO-8601 string."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        return float(value) / 1000.0 if value > 1e11 else float(value)
    if isinstance(value, str):
        try:
            from datetime import datetime

            text = value.strip().replace("Z", "+00:00")
            return datetime.fromisoformat(text).timestamp()
        except ValueError:
            try:
                return seconds(float(value))
            except ValueError:
                return None
    return None


# --------------------------------------------------------------------------
# Pilot connection: one short-lived Unix socket connection per tool call.


class PilotConnection:
    def __init__(self, path: str, deadline: float) -> None:
        self.path = path
        self.deadline = deadline
        self.buffer = b""
        self.events: list[dict[str, Any]] = []
        self.responses: dict[str, dict[str, Any]] = {}
        self.closed = False
        self._next = 0
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(max(0.05, min(CONNECT_TIMEOUT_S, deadline - time.monotonic())))
        try:
            sock.connect(path)
        except FileNotFoundError:
            sock.close()
            raise PilotUnavailable("missing", path)
        except ConnectionRefusedError:
            sock.close()
            raise PilotUnavailable("refused", path)
        except PermissionError:
            sock.close()
            raise PilotUnavailable("denied", path)
        except socket.timeout:
            sock.close()
            raise PilotUnavailable("timeout", path)
        except OSError as error:
            sock.close()
            raise PilotUnavailable("error", path, str(error))
        sock.setblocking(False)
        self.sock = sock

    def __enter__(self) -> "PilotConnection":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def send(self, method: str, params: dict[str, Any] | None = None) -> str:
        self._next += 1
        request_id = f"odc-{os.getpid()}-{self._next}"
        line = json.dumps({"id": request_id, "method": method, "params": params or {}}) + "\n"
        data = line.encode()
        while data:
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise PilotUnavailable("timeout", self.path)
            try:
                _, writable, _ = select.select([], [self.sock], [], remaining)
                if not writable:
                    continue
                sent = self.sock.send(data)
                data = data[sent:]
            except (BrokenPipeError, ConnectionResetError):
                raise PilotUnavailable("closed", self.path)
            except BlockingIOError:
                continue
        return request_id

    def pump(self, until: float) -> bool:
        """Read whatever arrives before `until`. Returns False once the pilot hangs up."""
        if self.closed:
            return False
        remaining = min(until, self.deadline) - time.monotonic()
        if remaining <= 0:
            return True
        try:
            readable, _, _ = select.select([self.sock], [], [], remaining)
        except (OSError, ValueError):
            self.closed = True
            return False
        if not readable:
            return True
        try:
            chunk = self.sock.recv(65536)
        except BlockingIOError:
            return True
        except OSError:
            self.closed = True
            return False
        if not chunk:
            self.closed = True
            return False
        self.buffer += chunk
        while b"\n" in self.buffer:
            raw, self.buffer = self.buffer.split(b"\n", 1)
            self._accept(raw)
        if len(self.buffer) > MAX_LINE_BYTES:
            self.buffer = b""  # an oversized line is dropped
        return True

    def _accept(self, raw: bytes) -> None:
        raw = raw.strip()
        if not raw:
            return
        try:
            message = json.loads(raw.decode("utf-8", "replace"))
        except ValueError:
            return  # tolerate garbage on the wire
        if not isinstance(message, dict):
            return
        if isinstance(message.get("event"), str):
            self.events.append(message)
        elif "id" in message:
            self.responses[str(message["id"])] = message

    def wait_response(self, request_id: str, timeout: float = CALL_TIMEOUT_S) -> dict[str, Any]:
        until = min(self.deadline, time.monotonic() + timeout)
        while request_id not in self.responses:
            if time.monotonic() >= until:
                raise PilotUnavailable("timeout", self.path)
            if not self.pump(until):
                raise PilotUnavailable("closed", self.path)
        response = self.responses.pop(request_id)
        error = response.get("error")
        if error is not None:
            if isinstance(error, dict):
                raise PilotError(str(error.get("code", "error")), one_line(error.get("message", ""), 300))
            raise PilotError("error", one_line(error, 300))
        result = response.get("result")
        return result if isinstance(result, dict) else {"value": result}

    def call(self, method: str, params: dict[str, Any] | None = None, timeout: float = CALL_TIMEOUT_S) -> dict[str, Any]:
        return self.wait_response(self.send(method, params), timeout)

    def take_events(self) -> list[dict[str, Any]]:
        events, self.events = self.events, []
        return events


# --------------------------------------------------------------------------
# Task following


class Tracker:
    """Folds pilot events into a snapshot of one task."""

    def __init__(self, task_id: str | None, status: dict[str, Any] | None = None) -> None:
        self.task_id = task_id
        self.state = "unknown"
        self.goal = ""
        self.steps = 0
        self.last_step: dict[str, Any] | None = None
        self.caption = ""
        self.review: dict[str, Any] | None = None
        self.new_review = False
        self.interrupted: dict[str, Any] | None = None
        self.done: dict[str, Any] | None = None
        self.error = ""
        self.connection_lost = False
        if status:
            self.state = str(status.get("state") or "unknown")
            task = status.get("task") if isinstance(status.get("task"), dict) else {}
            if task and (task_id is None or str(task.get("id")) == task_id):
                self.task_id = self.task_id or (str(task["id"]) if task.get("id") else None)
                self.goal = str(task.get("goal") or "")
                if isinstance(task.get("step"), int) and not isinstance(task.get("step"), bool):
                    self.steps = task["step"]

    def mine(self, event: dict[str, Any]) -> bool:
        """PILOT.md: every event that belongs to a task carries its task_id, and
        `say` / `continue` return the task_id, so events are filtered by it.
        An event without task_id is pilot-wide (state, error, caption)."""
        owner = event.get("task_id")
        if owner is None:
            return True
        if self.task_id is None:
            # Fallback for an older pilot whose `say` returned no task_id: adopt
            # the first task_id seen after the utterance was sent.
            self.task_id = str(owner)
            return True
        return str(owner) == self.task_id

    def feed(self, event: dict[str, Any]) -> None:
        name = event.get("event")
        if name == "state":
            self.state = str(event.get("state") or self.state)
            return
        if name == "error":
            if self.mine(event):
                self.error = one_line(event.get("message"), 300)
            return
        if name == "caption" or name == "spoke":
            if not self.mine(event):
                return
            self.caption = one_line(event.get("text"), 300)
            return
        if name not in {"plan", "step", "review", "review_result", "interrupted", "task_done"}:
            return  # heard and unknown events change nothing here
        if not self.mine(event):
            return
        if name == "step":
            n = event.get("n")
            if isinstance(n, int) and not isinstance(n, bool):
                self.steps = max(self.steps, n)
            else:
                self.steps += 1
            self.last_step = summarize_step(event)
        elif name == "review":
            self.review = {
                "title": one_line(event.get("title"), 200),
                "detail": one_line(event.get("detail"), 400),
                "risk": one_line(event.get("risk"), 20),
            }
            if event.get("timeout_ms") is not None:
                self.review["timeout_ms"] = event.get("timeout_ms")
            self.new_review = True
        elif name == "review_result":
            self.review = None
        elif name == "interrupted":
            self.interrupted = {"by": one_line(event.get("by"), 20), "ms": event.get("ms")}
        elif name == "task_done":
            self.done = {
                "ok": bool(event.get("ok")),
                "summary": clip(event.get("summary"), 1500),
                "steps": event.get("steps"),
                "ms": event.get("ms"),
                "first_action_ms": event.get("first_action_ms"),
            }

    def finished(self) -> bool:
        return self.done is not None or self.state == "stopped" or self.new_review

    def result(self, prefix: list[str] | None = None, extra: dict[str, Any] | None = None) -> str:
        lines = list(prefix or [])
        data: dict[str, Any] = {"ok": True, "task_id": self.task_id, "state": self.state}
        if self.done is not None:
            outcome = "finished" if self.done["ok"] else "ended without success"
            lines.append(f"Task {self.task_id} {outcome} after {self.done.get('steps', self.steps)} steps.")
            if self.done["summary"]:
                lines.append(f"Summary: {self.done['summary']}")
            data.update(status="done", result=self.done)
        else:
            data["status"] = "stopped" if self.state == "stopped" else "in_progress"
            label = "stopped" if self.state == "stopped" else "still in progress"
            lines.append(f"Task {self.task_id or '(id not yet assigned)'} is {label}: state {self.state}, {self.steps} steps so far.")
            if self.last_step:
                lines.append(f"Last step: {format_step(self.last_step)}")
            if self.caption:
                lines.append(f"Last caption: {self.caption}")
            if self.state == "stopped":
                lines.append("The assistant is stopped. Only the person at the screen can resume it.")
            elif not self.connection_lost:
                lines.append("Call desktop_wait with this task_id to keep following it.")
            data.update(steps=self.steps, last_step=self.last_step, caption=self.caption)
        if self.review:
            lines.append(
                f"Waiting for the user's review on screen ({self.review['risk']} risk): "
                f"{self.review['title']}. {self.review['detail']}".rstrip()
            )
            lines.append("Tell the user to look at the screen and answer it there. " + HUMAN_ONLY)
            data["review_waiting"] = self.review
        else:
            data["review_waiting"] = None
        if self.interrupted:
            data["interrupted"] = self.interrupted
        if self.error:
            lines.append(f"Last error: {self.error}")
            data["last_error"] = self.error
        if self.connection_lost:
            lines.append("The connection to the pilot dropped; call desktop_wait to check again.")
            data["connection_lost"] = True
        if self.goal:
            data["goal"] = one_line(self.goal, 300)
        if extra:
            data.update(extra)
        return render(lines, data)


def summarize_step(event: dict[str, Any]) -> dict[str, Any]:
    ms = event.get("ms") if isinstance(event.get("ms"), dict) else {}
    step = {
        "n": event.get("n"),
        "action": one_line(event.get("action"), 60),
        "target": target_label(event.get("target")),
        "risk": one_line(event.get("risk"), 20),
        "ok": event.get("ok"),
        "via": one_line(event.get("via"), 10),
        "ms": ms.get("total"),
    }
    if event.get("error"):
        step["error"] = one_line(event.get("error"), 200)
    return step


def format_step(step: dict[str, Any]) -> str:
    parts = [f"#{step.get('n')}", step.get("action") or "?"]
    if step.get("target"):
        parts.append(f"'{step['target']}'")
    parts.append(f"risk {step.get('risk') or '?'}")
    parts.append("ok" if step.get("ok") else "failed")
    if step.get("ms") is not None:
        parts.append(f"{step['ms']} ms")
    if step.get("error"):
        parts.append(f"({step['error']})")
    return " ".join(str(part) for part in parts)


def follow(conn: PilotConnection, tracker: Tracker, until: float) -> None:
    while True:
        for event in conn.take_events():
            tracker.feed(event)
        if tracker.finished() or time.monotonic() >= until:
            return
        if not conn.pump(until):
            for event in conn.take_events():
                tracker.feed(event)
            tracker.connection_lost = True
            return


# --------------------------------------------------------------------------
# Argument validation against the declared schemas


def validate(name: str, args: Any) -> dict[str, Any]:
    tool = next((t for t in TOOLS if t["name"] == name), None)
    if tool is None:
        raise UnknownTool(f"unknown tool: {name}")
    if args is None:
        args = {}
    if not isinstance(args, dict):
        raise InvalidArgs("arguments must be an object")
    schema = tool["inputSchema"]
    properties = schema.get("properties", {})
    for key in args:
        if key not in properties:
            raise InvalidArgs(f"unknown argument: {key}")
    for key in schema.get("required", []):
        if key not in args:
            raise InvalidArgs(f"missing required argument: {key}")
    for key, value in args.items():
        spec = properties[key]
        kind = spec.get("type")
        if kind == "string":
            if not isinstance(value, str):
                raise InvalidArgs(f"{key} must be a string")
            if len(value.strip()) < spec.get("minLength", 0):
                raise InvalidArgs(f"{key} must not be empty")
            if len(value) > spec.get("maxLength", MAX_TEXT_CHARS):
                raise InvalidArgs(f"{key} is longer than {spec.get('maxLength', MAX_TEXT_CHARS)} characters")
        elif kind in ("number", "integer"):
            if isinstance(value, bool) or not isinstance(value, (int, float)):
                raise InvalidArgs(f"{key} must be a {kind}")
            if kind == "integer" and not (isinstance(value, int) or float(value).is_integer()):
                raise InvalidArgs(f"{key} must be an integer")
            if value != value or ("minimum" in spec and value < spec["minimum"]) or (
                "maximum" in spec and value > spec["maximum"]
            ):
                raise InvalidArgs(f"{key} must be between {spec.get('minimum')} and {spec.get('maximum')}")
    return args


# --------------------------------------------------------------------------
# Tools


def review_from(raw: Any) -> dict[str, Any] | None:
    if not isinstance(raw, dict):
        return None
    review = {
        "title": one_line(raw.get("title"), 200),
        "detail": one_line(raw.get("detail"), 400),
        "risk": one_line(raw.get("risk"), 20),
    }
    if raw.get("timeout_ms") is not None:
        review["timeout_ms"] = raw.get("timeout_ms")
    return review


def error_message(raw: Any) -> str:
    """`last_error` is `{message, ts}` in PILOT.md; older pilots sent a string."""
    if isinstance(raw, dict):
        return one_line(raw.get("message"), 300)
    return one_line(raw, 300) if raw else ""


def history_entries(result: dict[str, Any]) -> list[Any]:
    """PILOT.md: `{task_id, entries}`. Older loose shapes are still accepted."""
    # A bare list arrives as {"value": [...]} from PilotConnection.call.
    return as_list(result, "entries", "history", "events", "items", "value")


def task_rows(result: dict[str, Any]) -> list[Any]:
    """PILOT.md: `{tasks: [...]}`. A bare list or `{items}` is still accepted."""
    return as_list(result, "tasks", "items", "value")


def stopped_reply(what: str, stopped_by: Any = None) -> str:
    by = f" (stopped by {one_line(stopped_by, 20)})" if stopped_by else ""
    return render(
        [f"The desktop assistant is stopped{by}. Only the person at the screen can resume it; {what} was not sent."],
        {"ok": False, "refused": "stopped", "state": "stopped", "stopped_by": stopped_by},
    )


class DesktopControl:
    def __init__(self, path_fn: Callable[[], str] = socket_path) -> None:
        self.path_fn = path_fn

    def invoke(self, name: str, args: Any) -> str:
        args = validate(name, args)
        handler = getattr(self, "tool_" + name)
        try:
            return handler(args)
        except PilotUnavailable as error:
            return not_running(error)
        except PilotError as error:
            if error.code == "stopped":
                # The pilot refuses utterances while the stop latch is set; our
                # own check comes first, this covers a stop that landed between.
                return stopped_reply("nothing")
            if error.code == "review_open":
                # PILOT.md: agent text while a review is open is refused and
                # changes nothing. Our own status check comes first; this covers
                # a review that opened between the check and the request.
                return render(
                    [
                        "A review card is open on screen; only the person at the screen can answer it. "
                        "The request was refused and the action under review was not changed.",
                        "Ask the person to answer the card, then try again. " + HUMAN_ONLY,
                    ],
                    {
                        "ok": False,
                        "refused": "review_open",
                        "state": "review",
                        "pilot_error": {"code": error.code, "message": error.message},
                    },
                )
            if error.code in ("paused", "waiting_for_person"):
                # PILOT.md: an agent cannot lift the person's pause or answer a
                # question the assistant asked the person. Nothing was changed.
                why = ("The person paused the assistant; only they can continue it."
                       if error.code == "paused" else
                       "The assistant asked the person a question and is waiting for their answer; "
                       "an agent cannot answer it for them.")
                return render(
                    [why + " The request was refused and nothing was changed.", HUMAN_ONLY],
                    {
                        "ok": False,
                        "refused": error.code,
                        "pilot_error": {"code": error.code, "message": error.message},
                    },
                )
            if error.code == "no_review":
                return render(
                    ["No review card is open any more; nothing was answered or cancelled."],
                    {"ok": False, "pilot_error": {"code": error.code, "message": error.message}},
                )
            return render(
                [f"The desktop assistant refused the request: {error.message or error.code}"],
                {"ok": False, "pilot_error": {"code": error.code, "message": error.message}},
            )

    def connect(self, budget: float) -> PilotConnection:
        return PilotConnection(self.path_fn(), time.monotonic() + budget)

    @staticmethod
    def _legacy_review_and_error(conn: PilotConnection, task_id: str) -> tuple[dict[str, Any] | None, str]:
        """For an older pilot whose `status` has no `review` / `last_error`."""
        review, last_error = None, ""
        try:
            entries = history_entries(conn.call("history", {"task_id": task_id, "limit": 50}, timeout=1.0))
        except (PilotError, PilotUnavailable):
            return None, ""
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            kind = entry.get("event")
            if kind == "review":
                review = review_from(entry)
            elif kind == "review_result":
                review = None
            elif kind == "error":
                last_error = one_line(entry.get("message"), 300)
        return review, last_error

    # ---- read-only

    def tool_desktop_status(self, _args: dict[str, Any]) -> str:
        with self.connect(CALL_TIMEOUT_S + 1.5) as conn:
            status = conn.call("status")
            state = str(status.get("state") or "unknown")
            task = status.get("task") if isinstance(status.get("task"), dict) else {}
            task_id = str(task.get("id")) if task.get("id") else None
            review = review_from(status.get("review"))
            last_error = error_message(status.get("last_error"))
            legacy = "review" not in status and "last_error" not in status
            if legacy and task_id:
                review, last_error = self._legacy_review_and_error(conn, task_id)
        stopped_by = status.get("stopped_by")
        if state != "review" and not status.get("review"):
            review = None
        lines = [f"Desktop assistant is running. State: {state}."]
        if task_id:
            step = task.get("step")
            progress = f"step {step}" if step is not None else "no steps yet"
            lines.append(f"Current task {task_id}: {one_line(task.get('goal'), 300)} ({progress}).")
        else:
            lines.append("No current task.")
        if review or state == "review":
            if review:
                lines.append(f"A review card is waiting on screen ({review['risk']} risk): {review['title']}. {review['detail']}".rstrip())
            else:
                lines.append("A review card is waiting on screen.")
            lines.append("Tell the user to look at the screen and answer it there. " + HUMAN_ONLY)
        if state == "stopped":
            by = f" (by {one_line(stopped_by, 20)})" if stopped_by else ""
            lines.append(f"The stop latch is set{by}. Only the person at the screen can resume.")
        if last_error:
            lines.append(f"Last error: {last_error}")
        models = status.get("models") if isinstance(status.get("models"), dict) else {}
        deskd = status.get("deskd") if isinstance(status.get("deskd"), dict) else {}
        data = {
            "ok": True,
            "pilot": "running",
            "state": state,
            "stopped_by": stopped_by if state == "stopped" else None,
            "task": {
                "id": task_id,
                "goal": one_line(task.get("goal"), 300),
                "step": task.get("step"),
                "state": task.get("state"),
            } if task_id else None,
            "review_waiting": review,
            "last_error": last_error or None,
            "session_id": status.get("session_id"),
            "models": {k: one_line(v, 80) for k, v in models.items()} if models else None,
            "deskd": {"version": deskd.get("version"), "permissions": deskd.get("permissions")} if deskd else None,
        }
        return render(lines, data)

    def tool_desktop_tasks(self, args: dict[str, Any]) -> str:
        limit = int(args.get("limit", 10))
        with self.connect(CALL_TIMEOUT_S + 0.5) as conn:
            rows = task_rows(conn.call("tasks", {"limit": limit}))
        tasks = []
        for order, row in enumerate(rows):
            if not isinstance(row, dict):
                continue
            started, ended = seconds(row.get("started")), seconds(row.get("ended"))
            if isinstance(row.get("ms"), (int, float)) and not isinstance(row.get("ms"), bool):
                duration = round(row["ms"] / 1000.0, 1)
            elif started is not None and ended is not None:
                duration = round(ended - started, 1)
            else:
                duration = None
            item = {
                "id": one_line(row.get("id"), 80),
                "goal": one_line(row.get("goal"), 160),
                "state": one_line(row.get("state"), 20),
                "duration_s": duration,
                "session_id": row.get("session_id"),
            }
            for key in ("ok", "steps", "parent"):
                if row.get(key) is not None:
                    item[key] = row[key]
            # Newest first by start time; the pilot's own order breaks ties.
            tasks.append((-(started or 0.0), order, item))
        tasks.sort(key=lambda entry: (entry[0], entry[1]))
        items = [item for _, _, item in tasks][:limit]
        lines = [f"{len(items)} recent task(s)." if items else "No tasks recorded yet."]
        for item in items:
            duration = f", {item['duration_s']} s" if item["duration_s"] is not None else ""
            extra = ""
            if "ok" in item:
                extra += ", ok" if item["ok"] else ", not ok"
            if "steps" in item:
                extra += f", {item['steps']} steps"
            if "parent" in item:
                extra += f", follows {one_line(item['parent'], 40)}"
            lines.append(f"- {item['id']} [{item['state']}{duration}{extra}] {item['goal']}")
        return render(lines, {"ok": True, "tasks": items})

    def tool_desktop_history(self, args: dict[str, Any]) -> str:
        limit = int(args.get("limit", 20))
        with self.connect(CALL_TIMEOUT_S + 0.5) as conn:
            params: dict[str, Any] = {"limit": MAX_HISTORY_ENTRIES * 4}
            if args.get("task_id"):
                params["task_id"] = args["task_id"]
            result = conn.call("history", params)  # default: current or most recent task
        raw = history_entries(result)
        task_id = result.get("task_id") or args.get("task_id")
        if task_id is None:
            task_id = next((str(e.get("task_id")) for e in raw if isinstance(e, dict) and e.get("task_id")), None)
        entries: list[dict[str, Any]] = []
        for entry in raw:
            if not isinstance(entry, dict):
                continue
            kind = entry.get("event")
            if kind == "step":
                entries.append(dict(summarize_step(entry), kind="step"))
            elif kind == "review":
                entries.append({"kind": "review", "title": one_line(entry.get("title"), 160), "risk": one_line(entry.get("risk"), 20)})
            elif kind == "review_result":
                entries.append({"kind": "review_result", "decision": one_line(entry.get("decision"), 20), "via": one_line(entry.get("via"), 20)})
            elif kind == "interrupted":
                entries.append({"kind": "interrupted", "by": one_line(entry.get("by"), 20), "ms": entry.get("ms")})
            elif kind == "error":
                entries.append({"kind": "error", "message": one_line(entry.get("message"), 200)})
            elif kind == "task_done":
                entries.append({"kind": "task_done", "ok": bool(entry.get("ok")), "summary": one_line(entry.get("summary"), 400), "steps": entry.get("steps"), "ms": entry.get("ms")})
            # model inputs/outputs and other journal lines are never returned
        entries = entries[-limit:]
        lines = [f"History of task {task_id or '(latest)'}: {len(entries)} entr{'y' if len(entries) == 1 else 'ies'}."]
        for entry in entries:
            kind = entry["kind"]
            if kind == "step":
                lines.append("- step " + format_step(entry))
            elif kind == "review":
                lines.append(f"- review ({entry['risk']}): {entry['title']}")
            elif kind == "review_result":
                lines.append(f"- review answered: {entry['decision']} via {entry['via']}")
            elif kind == "interrupted":
                lines.append(f"- interrupted by {entry['by']}")
            elif kind == "error":
                lines.append(f"- error: {entry['message']}")
            else:
                lines.append(f"- done, {'ok' if entry['ok'] else 'not ok'}: {entry['summary']}")
        return render(lines, {"ok": True, "task_id": task_id, "entries": entries})

    def tool_desktop_wait(self, args: dict[str, Any]) -> str:
        task_id = args["task_id"]
        wait_s = float(args.get("wait_s", DEFAULT_WAIT_S))
        start = time.monotonic()
        with PilotConnection(self.path_fn(), start + wait_s + GRACE_S) as conn:
            status = conn.call("status")
            task = status.get("task") if isinstance(status.get("task"), dict) else {}
            if str(task.get("id")) != task_id:
                return self._not_current(conn, task_id, status)
            tracker = Tracker(task_id, status)
            review = status.get("review")
            if isinstance(review, dict) and str(review.get("task_id", task_id)) == task_id:
                tracker.review = review_from(review)
            elif tracker.state == "review" and "review" not in status:
                tracker.review, _ = self._legacy_review_and_error(conn, task_id)
            # A review already open before this call does not end the wait early.
            tracker.new_review = False
            follow(conn, tracker, start + wait_s)
            return tracker.result()

    @staticmethod
    def _not_current(conn: PilotConnection, task_id: str, status: dict[str, Any]) -> str:
        tracker = Tracker(task_id)
        tracker.state = str(status.get("state") or "unknown")
        done = None
        for entry in history_entries(conn.call("history", {"task_id": task_id, "limit": 200})):
            if isinstance(entry, dict) and entry.get("event") == "task_done":
                done = entry
        if done is not None:
            tracker.feed(done)
            return tracker.result()
        rows = task_rows(conn.call("tasks", {"limit": MAX_TASK_ROWS}))
        row = next((r for r in rows if isinstance(r, dict) and str(r.get("id")) == task_id), None)
        if row is None:
            return render(
                [f"No task {task_id} is known to the desktop assistant. Use desktop_tasks to list tasks."],
                {"ok": False, "task_id": task_id, "status": "unknown_task"},
            )
        recorded = one_line(row.get("state"), 20)
        lines = [f"Task {task_id} is not the current task; its recorded state is {recorded}."]
        data = {"ok": True, "task_id": task_id, "status": "not_current", "recorded_state": recorded}
        for key in ("ok", "steps"):
            if row.get(key) is not None:
                data["task_" + key] = row[key]
        return render(lines, data)

    # ---- acting

    def tool_desktop_task(self, args: dict[str, Any]) -> str:
        goal = args["goal"].strip()
        wait_s = float(args.get("wait_s", DEFAULT_WAIT_S))
        continue_id = args.get("continue_task_id")
        start = time.monotonic()
        with PilotConnection(self.path_fn(), start + wait_s + GRACE_S) as conn:
            status = conn.call("status")
            state = str(status.get("state") or "unknown")
            refusal = self._refuse_new_task(state, status)
            if refusal:
                return refusal
            if continue_id:
                # One call: starts a new task carrying the parent's context.
                reply = conn.call("continue", {"task_id": continue_id, "text": goal, "source": SAY_SOURCE})
            else:
                reply = conn.call("say", {"text": goal, "source": SAY_SOURCE})
            tracker = Tracker(str(reply["task_id"]) if reply.get("task_id") else None)
            tracker.state = state
            tracker.goal = goal
            follow(conn, tracker, start + wait_s)
            if tracker.task_id is None and not tracker.connection_lost and time.monotonic() < start + wait_s + GRACE_S - 0.5:
                # Fallback for an older pilot that returned no task_id and sent no task events yet.
                try:
                    late = conn.call("status", timeout=0.5)
                    late_task = late.get("task") if isinstance(late.get("task"), dict) else {}
                    if late_task.get("id"):
                        tracker.task_id = str(late_task["id"])
                        tracker.state = str(late.get("state") or tracker.state)
                except (PilotError, PilotUnavailable):
                    pass
            extra: dict[str, Any] = {"turn_id": reply.get("turn_id")}
            if continue_id:
                extra["parent"] = reply.get("parent") or continue_id
            return tracker.result(["Goal sent to the desktop assistant."], extra)

    @staticmethod
    def _refuse_new_task(state: str, status: dict[str, Any]) -> str | None:
        if state == "stopped":
            return stopped_reply("no goal", status.get("stopped_by"))
        if state in BUSY_STATES:
            task = status.get("task") if isinstance(status.get("task"), dict) else {}
            lines = [
                f"The desktop assistant is busy (state {state}) with task {task.get('id')}: {one_line(task.get('goal'), 200)}.",
                "No goal was sent. Use desktop_redirect to correct the running task, desktop_wait to follow it, or desktop_stop to stop it.",
            ]
            if state == "review":
                lines.append("A review card is waiting on screen; only the user can answer it.")
            return render(lines, {"ok": False, "refused": "busy", "state": state, "task_id": task.get("id")})
        return None

    def tool_desktop_redirect(self, args: dict[str, Any]) -> str:
        text = args["text"].strip()
        with self.connect(2 * CALL_TIMEOUT_S + 0.5) as conn:
            status = conn.call("status")
            state = str(status.get("state") or "unknown")
            task = status.get("task") if isinstance(status.get("task"), dict) else {}
            if state == "stopped":
                return stopped_reply("the correction", status.get("stopped_by"))
            if state == "review" or status.get("review"):
                # The pilot refuses agent text while a review is open (review_open);
                # refusing here first keeps the request from reaching it at all.
                # Cancelling what the person is looking at is their call, not an agent's.
                review = review_from(status.get("review"))
                title = f": {review['title']}" if review and review["title"] else ""
                return render(
                    [
                        f"A review card is open on screen{title}. The correction was not sent: an agent may not cancel or answer the action the person is reviewing.",
                        "Ask the person to answer the card at the screen, then redirect. " + HUMAN_ONLY,
                    ],
                    {"ok": False, "refused": "review_open", "state": state, "task_id": task.get("id"), "review_waiting": review},
                )
            if state == "paused":
                # Paused means the person is using the machine or told the assistant
                # to wait. A correction from an agent would set it moving again.
                return render(
                    [
                        "The assistant is paused: the person is using the machine or asked it to wait. "
                        "The correction was not sent. Try again once it is working again, or ask the person.",
                        HUMAN_ONLY,
                    ],
                    {"ok": False, "refused": "paused", "state": state, "task_id": task.get("id")},
                )
            if state not in ACTIVE_STATES or not task.get("id"):
                return render(
                    [f"No task is running (state {state}); nothing to redirect. Use desktop_task to start one."],
                    {"ok": False, "refused": "no_task", "state": state},
                )
            reply = conn.call("say", {"text": text, "source": SAY_SOURCE})
        task_id = reply.get("task_id") or task.get("id")
        lines = [f"Correction sent to task {task_id}. The assistant drops the step in flight and replans.", "Use desktop_wait to follow it."]
        return render(lines, {"ok": True, "task_id": task_id, "turn_id": reply.get("turn_id"), "state_before": state})

    def tool_desktop_stop(self, _args: dict[str, Any]) -> str:
        with self.connect(CALL_TIMEOUT_S) as conn:
            result = conn.call("stop", timeout=CALL_TIMEOUT_S - 0.2)
        state = result.get("state", "stopped")
        already = bool(result.get("already"))
        first = "The desktop assistant was already stopped." if already else f"Desktop assistant stopped (state {state})."
        return render(
            [first, "Only the person at the screen can resume it."],
            {"ok": True, "state": state, "already": already},
        )


# --------------------------------------------------------------------------
# JSON-RPC over stdio


def rpc_error(message_id: Any, code: int, message: str) -> dict[str, Any]:
    return {"jsonrpc": "2.0", "id": message_id, "error": {"code": code, "message": message}}


class Server:
    def __init__(self, control: DesktopControl, out: Any = None) -> None:
        self.control = control
        self.out = out or sys.stdout
        self.lock = threading.Lock()
        self._slots = threading.BoundedSemaphore(MAX_CALLS_IN_FLIGHT)

    def write(self, response: dict[str, Any]) -> None:
        line = json.dumps(response, separators=(",", ":"), ensure_ascii=False)
        with self.lock:
            self.out.write(line + "\n")
            self.out.flush()

    def handle(self, raw: str) -> threading.Thread | None:
        """Answer one wire line. invoke_tool runs on its own thread so a stop
        is never queued behind a long wait."""
        if not raw.strip():
            return None
        try:
            message = json.loads(raw)
        except ValueError:
            self.write(rpc_error(None, -32700, "parse error"))
            return None
        if not isinstance(message, dict):
            self.write(rpc_error(None, -32600, "invalid request"))
            return None
        message_id = message.get("id")
        if message_id is None:
            return None  # notification: never answered
        method = message.get("method")
        if not isinstance(method, str):
            self.write(rpc_error(message_id, -32600, "invalid request: method must be a string"))
            return None
        if method == "list_tools":
            self.write({"jsonrpc": "2.0", "id": message_id, "result": {"tools": TOOLS}})
            return None
        if method != "invoke_tool":
            self.write(rpc_error(message_id, -32601, f"method not found: {method}"))
            return None
        params = message.get("params")
        if not isinstance(params, dict) or not isinstance(params.get("name"), str):
            self.write(rpc_error(message_id, -32602, "invoke_tool params must be an object with a string name"))
            return None
        # A stop is never refused or queued: it does not take a slot.
        slot = params["name"] != "desktop_stop"
        if slot and not self._slots.acquire(blocking=False):
            self.write(rpc_error(message_id, -32000, f"busy: {MAX_CALLS_IN_FLIGHT} calls already in flight"))
            return None
        thread = threading.Thread(target=self._invoke, args=(message_id, params["name"], params.get("args"), slot), daemon=True)
        thread.start()
        return thread

    def _invoke(self, message_id: Any, name: str, args: Any, slot: bool = False) -> None:
        try:
            response = {"jsonrpc": "2.0", "id": message_id, "result": self.control.invoke(name, args)}
        except UnknownTool as error:
            response = rpc_error(message_id, -32601, str(error))
        except InvalidArgs as error:
            response = rpc_error(message_id, -32602, str(error))
        except Exception as error:  # one bad call never kills the plugin
            print(f"{PLUGIN_NAME} internal error: {type(error).__name__}: {error}", file=sys.stderr, flush=True)
            response = rpc_error(message_id, -32603, "internal plugin error")
        finally:
            if slot:
                self._slots.release()
        self.write(response)

    def serve(self, stream: Any = None) -> int:
        threads: list[threading.Thread] = []
        for raw in stream or sys.stdin:
            thread = self.handle(raw)
            if thread is not None:
                threads = [t for t in threads if t.is_alive()] + [thread]
        for thread in threads:  # EOF: let calls in flight answer, bounded by their own deadlines
            thread.join(MAX_WAIT_S + GRACE_S + 1)
        return 0


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv == ["--check"]:
        print(json.dumps({"ok": True, "tools": TOOL_NAMES, "socket": socket_path()}))
        return 0
    if argv:
        print(f"usage: {Path(__file__).name} [--check]", file=sys.stderr)
        return 2
    return Server(DesktopControl()).serve()


if __name__ == "__main__":
    raise SystemExit(main())
