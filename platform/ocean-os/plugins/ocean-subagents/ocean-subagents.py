#!/usr/bin/env python3
"""Permission-gated Ocean subagents as an ocean-plugin subprocess."""

from __future__ import annotations

import argparse
import contextlib
import datetime as dt
import fcntl
import hashlib
import http.client
import json
import os
import re
import secrets
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 2
LEGACY_SCHEMA_VERSION = 1
MAX_ACTIVE = 4
MAX_RETAINED_RUNS = 200
MAX_RETAINED_REFUSALS = 200
MAX_OUTPUT_BYTES = 24_000
MAX_RESULT_FIELD_BYTES = 4_000
STRUCTURED_RESULT_FORMAT = "structured_v1"
WORKER_RESULT_VERSION = 1
WORKER_RESULT_FIELDS = {"success": "summary", "failure": "message"}
MAX_TASK_BYTES = 64_000
DEFAULT_TIMEOUT = 600
MAX_TIMEOUT = 1800
# A turn is registered before its ACK, so the daemon always knows a request the
# plugin just started. The grace only covers an out-of-order read.
LOST_GRACE_SECONDS = 5
WATCHDOG_ATTEMPTS = 6
WATCHDOG_RETRY_SECONDS = 10
WORKER_AGENT = "ocean-subagent-worker"
SUBAGENT_TOOL_PREFIX = "plugin__ocean-subagents__"
# The per-user state root has one writer at a time. A plugin process holds this
# kernel lock for its whole life; a second process on the same root refuses
# before it reads state or calls the daemon.
CUSTODY_LOCK_NAME = ".custody.lock"
# Dispatches whose outcome is unknown are held, not guessed or replayed. A hold
# this old is reported as still unresolved; nothing clears it automatically.
UNRESOLVED_NOTICE_AGE_SECONDS = 24 * 3600
# Built-in tools every daemon build registers. The worker's allowlist must name
# at least one of these for narrowing to be certain.
ALWAYS_PRESENT_TOOLS = frozenset(
    {"read", "ls", "grep", "glob", "bash", "edit", "write", "web_fetch"}
)
THINKING_LEVELS = ("off", "minimal", "low", "medium", "high", "xhigh", "max")
ACTIVE_STATES = {"queued", "running", "waiting_for_permission", "cancelling"}
TERMINAL_STATES = {"completed", "failed", "cancelled", "lost"}
# Dispatch journal. One entry per child turn this plugin actually sent, kept
# until superseded by a follow-up or retention prunes its run. Unresolved
# evidence is never compacted. The daemon mints the request id and offers no
# caller key to find it again, so the only truthful record of a lost
# acknowledgement is the fact that something was sent.
DISPATCH_PHASES = {"prepared", "attempting", "accepted", "unresolved"}
UNRESOLVED_PHASES = {"prepared", "attempting", "unresolved"}
MAX_DISPATCH_RESPONSE_BYTES = 16 * 1024
DISPATCH_FORBIDDEN_STATES = ("429", "400", "409")
LOST_ERROR = (
    "the daemon no longer tracks this turn (it restarted, or the finished turn aged out of "
    "its request registry); output is what the child wrote in this turn, if anything, and "
    "may be incomplete. Use send to continue the child session."
)
REQUEST_STATE_MAP = {
    "queued": "queued",
    "running": "running",
    "waiting_for_permission": "waiting_for_permission",
    "cancelling": "cancelling",
    "completed": "completed",
    "errored": "failed",
    "cancelled": "cancelled",
}

TOOLS = [
    {
        "name": "spawn",
        "description": "Start a bounded Ocean subagent in a new durable child session. Returns immediately with run_id, turn_id, and session_id. Use status or wait to collect its result.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "The complete task for the subagent."},
                "role": {"type": "string", "description": "Short specialist role, for example reviewer or researcher."},
                "cwd": {"type": "string", "description": "Absolute working directory. Defaults to the configured subagent working directory."},
                "model": {"type": "string", "description": "Optional Ocean model id or alias for this child turn. Omit to use the daemon's current model; a name the daemon cannot route fails the child turn."},
                "thinking_level": {"type": "string", "enum": ["off", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "Optional reasoning effort for this child. Omit to use the model's default."},
                "timeout_seconds": {"type": "integer", "minimum": 30, "maximum": 1800, "description": "Elapsed-time ceiling; default 600 seconds."},
                "result_format": {
                    "type": "string",
                    "enum": ["text", STRUCTURED_RESULT_FORMAT],
                    "description": "Worker result format, inherited by follow-ups. Defaults to text.",
                },
            },
            "required": ["task"],
        },
    },
    {
        "name": "status",
        "description": "Refresh one Ocean subagent from daemon request/session truth and return its status and result when complete. Status lost means the daemon no longer tracks the turn; output is then whatever the child wrote in that turn.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {"run_id": {"type": "string"}},
            "required": ["run_id"],
        },
    },
    {
        "name": "wait",
        "description": "Wait up to 20 seconds for one Ocean subagent, then return its current status and result. Returns early when the run finishes or raises a permission prompt not yet reported. Call again when still running.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_id": {"type": "string"},
                "timeout_seconds": {"type": "number", "minimum": 0, "maximum": 20},
            },
            "required": ["run_id"],
        },
    },
    {
        "name": "send",
        "description": "Send a follow-up task to a finished Ocean subagent's existing durable session (completed, failed, cancelled, or lost). Returns immediately with the new turn id.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_id": {"type": "string"},
                "message": {"type": "string"},
            },
            "required": ["run_id", "message"],
        },
    },
    {
        "name": "permissions",
        "description": "List pending permission requests for one Ocean subagent. Inspect these before calling decide.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {"run_id": {"type": "string"}},
            "required": ["run_id"],
        },
    },
    {
        "name": "decide",
        "description": "Resolve one pending child permission after operator review. The permission must belong to this run and expected_tool must match daemon truth.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_id": {"type": "string"},
                "permission_id": {"type": "string"},
                "expected_tool": {"type": "string"},
                "decision": {"type": "string", "enum": ["allow", "allow_session", "deny"]},
                "reason": {"type": "string"},
            },
            "required": ["run_id", "permission_id", "expected_tool", "decision"],
        },
    },
    {
        "name": "cancel",
        "description": "Cancel the active turn for an Ocean subagent run.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {"run_id": {"type": "string"}},
            "required": ["run_id"],
        },
    },
    {
        "name": "list",
        "description": "List Ocean subagent runs persisted by this plugin, newest first.",
        "writesFiles": False,
        "inputSchema": {
            "type": "object",
            "properties": {"active_only": {"type": "boolean"}},
        },
    },
]


class PluginError(Exception):
    pass


class DispatchRefused(PluginError):
    """The daemon answered the dispatch without registering a turn.

    Raised only for the statuses the daemon uses before it registers a request
    (capacity, cwd/binding/project and session-busy refusals), so no request
    was created and nothing can be running. Its message is the daemon's own
    bounded refusal text and may be shown to the parent.
    """

    def __init__(self, message: str, status: int):
        super().__init__(message)
        self.status = status


DEFAULT_DAEMON_URL = "http://127.0.0.1:4780"
RUNS_LOCK_NAME = "runs.json.lock"


def now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds")


def parse_iso(value: str) -> dt.datetime:
    return dt.datetime.fromisoformat(value.replace("Z", "+00:00"))


def bounded_text(value: Any, field: str, maximum: int, required: bool = True) -> str | None:
    if value is None and not required:
        return None
    if not isinstance(value, str):
        raise PluginError(f"{field} must be a string")
    text = value.strip()
    if required and not text:
        raise PluginError(f"{field} must not be empty")
    if len(text.encode()) > maximum:
        raise PluginError(f"{field} exceeds {maximum} bytes")
    return text


def canonical_uuid(value: Any) -> str | None:
    """The daemon's ids are canonical UUIDs. Anything else is not one."""
    if not isinstance(value, str):
        return None
    try:
        parsed = uuid.UUID(value)
    except ValueError:
        return None
    return value if str(parsed) == value.lower() and value == str(parsed) else None


def state_root() -> Path:
    configured = os.environ.get("OCEAN_SUBAGENT_STATE_DIR")
    if configured:
        return Path(configured).expanduser()
    xdg = os.environ.get("XDG_STATE_HOME")
    if xdg:
        return Path(xdg).expanduser() / "ocean/subagents"
    return Path.home() / ".local/state/ocean/subagents"


def _same_object(left: os.stat_result, right: os.stat_result) -> bool:
    return (left.st_dev, left.st_ino) == (right.st_dev, right.st_ino)


def _owner_only(stat_result: os.stat_result, label: str) -> None:
    if stat_result.st_uid != os.getuid():
        raise PluginError(f"subagent state {label} is not owned by this user")
    if stat.S_IMODE(stat_result.st_mode) & 0o077:
        raise PluginError(
            f"subagent state {label} is accessible by other users; refusing shared custody"
        )


def _open_nofollow(path: str | Path, flags: int) -> int:
    return os.open(path, flags | os.O_RDONLY | getattr(os, "O_CLOEXEC", 0), 0o600)


def acquire_custody(root: Path) -> int:
    """Take sole custody of the state root and return the held lock descriptor.

    One root has one writer. The lock is a kernel `flock` on `.custody.lock`
    that this process keeps until it exits, so a second plugin process on the
    same root is refused here, before it reads state or calls the daemon. The
    daemon may host more than one plugin process, and each keeps a cached copy
    of every run; without this lock a later write from one process replaces the
    file with its own cache and silently drops the other's runs.

    Symlink and relative aliases of one directory are one root: the root is
    resolved first and the lock taken on the resolved directory. The descriptor
    is not inherited by children, and nothing here ever removes or recreates the
    lock file to break contention.
    """
    if not hasattr(os, "flock") or os.open not in os.supports_dir_fd:
        raise PluginError("subagent state custody is unsupported on this platform")
    try:
        # A missing root is created under the same private-mode rule it must
        # keep. `resolve` follows symlink aliases so they share custody.
        root.mkdir(parents=True, mode=0o700, exist_ok=True)
        canonical = Path(os.path.realpath(root)).resolve(strict=True)
    except OSError as error:
        raise PluginError(f"subagent state root is unavailable: {error}") from error
    if not canonical.is_dir():
        raise PluginError("subagent state root is not a directory")
    directory_fd = -1
    try:
        directory_fd = _open_nofollow(canonical, os.O_RDONLY | os.O_DIRECTORY)
        directory_stat = os.fstat(directory_fd)
        _owner_only(directory_stat, "root")
        if not stat.S_ISDIR(directory_stat.st_mode):
            raise PluginError("subagent state root is not a directory")
        # The path the process was given must still be the directory that was
        # just pinned; a root replaced in between is not adopted.
        if not _same_object(directory_stat, os.stat(root, follow_symlinks=True)):
            raise PluginError("subagent state root changed while custody was taken")
        try:
            lock_fd = os.open(
                CUSTODY_LOCK_NAME,
                os.O_RDWR
                | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_NOFOLLOW", 0)
                | os.O_CREAT,
                0o600,
                dir_fd=directory_fd,
            )
        except FileExistsError as error:  # O_EXCL is not set; defensive only
            raise PluginError("subagent state custody lock is unavailable") from error
        try:
            lock_stat = os.fstat(lock_fd)
            _owner_only(lock_stat, "custody lock")
            if not stat.S_ISREG(lock_stat.st_mode) or lock_stat.st_nlink != 1:
                raise PluginError("subagent state custody lock is not a regular private file")
            if lock_stat.st_size:
                raise PluginError("subagent state custody lock is not empty")
            if not _same_object(lock_stat, os.stat(CUSTODY_LOCK_NAME, dir_fd=directory_fd)):
                raise PluginError("subagent state custody lock changed while custody was taken")
        except BaseException:
            os.close(lock_fd)
            raise
        try:
            os.flock(lock_fd, os.LOCK_EX | os.LOCK_NB)
        except OSError as error:
            os.close(lock_fd)
            raise PluginError(ANOTHER_OWNER) from error
    except BaseException:
        if directory_fd >= 0:
            os.close(directory_fd)
        raise
    # Only the lock descriptor is kept: it is what carries the kernel lock, and
    # every store path is revalidated against it before a mutation.
    os.close(directory_fd)
    return lock_fd


ANOTHER_OWNER = (
    "another ocean-subagents process already owns this subagent state root; "
    "this process will not read or change its runs"
)
UNKNOWN_DISPATCH = (
    "the Ocean daemon's answer to this dispatch was lost or unreadable; the child turn may "
    "or may not be running. Its outcome is held as unknown and will not be sent again. "
    "Check the daemon's own request list before starting another turn for this work."
)


def default_cwd() -> str:
    configured = os.environ.get("OCEAN_SUBAGENT_DEFAULT_CWD")
    return configured or str(Path.home())


def validate_cwd(raw: Any) -> str:
    text = bounded_text(raw if raw is not None else default_cwd(), "cwd", 4096)
    assert text is not None
    path = Path(text).expanduser()
    if not path.is_absolute():
        raise PluginError("cwd must be an absolute path")
    try:
        resolved = path.resolve(strict=True)
    except OSError as error:
        raise PluginError(f"cwd is unavailable: {error}") from error
    if not resolved.is_dir():
        raise PluginError("cwd must be a directory")
    return str(resolved)


def validate_timeout(value: Any, default: int = DEFAULT_TIMEOUT) -> int:
    if value is None:
        return default
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise PluginError("timeout_seconds must be a number")
    seconds = int(value)
    if seconds < 30 or seconds > MAX_TIMEOUT:
        raise PluginError(f"timeout_seconds must be between 30 and {MAX_TIMEOUT}")
    return seconds


def validate_thinking_level(value: Any) -> str | None:
    if value is None or value == "":
        return None
    level = value.strip().lower() if isinstance(value, str) else None
    if level not in THINKING_LEVELS:
        raise PluginError("thinking_level must be one of: " + ", ".join(THINKING_LEVELS))
    return level


def last_assistant_text(session: dict[str, Any], *, final_only: bool = False) -> str | None:
    """The newest assistant text of the latest turn.

    The scan stops at the newest prompt. The daemon saves a turn's prompt
    before any provider call, so anything older belongs to an earlier turn and
    must not be reported as this one's result. A user row with neither text nor
    images is a note the runtime wrote into the turn, not a prompt.
    """
    transcript = session.get("transcript", [])
    for row in reversed(transcript if isinstance(transcript, list) else []):
        if not isinstance(row, dict):
            continue
        if row.get("role") == "user" and (row.get("text") or row.get("images")):
            return None
        if row.get("role") == "assistant":
            text = row.get("text")
            if isinstance(text, str) and (final_only or text.strip()):
                return text
        if final_only:
            # A trailing tool row cannot make an earlier assistant message
            # the completed result.
            return None
    return None


def bounded_output(text: str) -> tuple[str, bool]:
    # One character takes at least one UTF-8 byte. Encode only a bounded prefix.
    encoded = text[: MAX_OUTPUT_BYTES + 1].encode()
    if len(encoded) <= MAX_OUTPUT_BYTES:
        return text, False
    return encoded[:MAX_OUTPUT_BYTES].decode(errors="ignore"), True


def strict_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def reject_json_constant(value: str) -> None:
    raise ValueError(f"invalid JSON constant: {value}")


def validate_worker_result(text: str | None, truncated: bool) -> dict[str, Any]:
    def invalid(code: str) -> dict[str, Any]:
        return {"version": WORKER_RESULT_VERSION, "kind": "validation_error", "code": code}

    if truncated:
        return invalid("output_too_large")
    if text is None or not text.strip():
        return invalid("missing_output")
    try:
        result = json.loads(text, object_pairs_hook=strict_object, parse_constant=reject_json_constant)
    except ValueError:
        return invalid("invalid_json")
    except RecursionError:
        return invalid("invalid_schema")
    if not isinstance(result, dict):
        return invalid("invalid_schema")
    version = result.get("version")
    if type(version) is not int:
        return invalid("invalid_schema")
    if version != WORKER_RESULT_VERSION:
        return invalid("unsupported_version")

    kind = result.get("kind")
    field = WORKER_RESULT_FIELDS.get(kind) if isinstance(kind, str) else None
    if field is None or result.keys() != {"version", "kind", field}:
        return invalid("invalid_schema")
    # The closed schema is flat. Every nested object or array is invalid.
    value = result[field]
    if not isinstance(value, str) or not value.strip():
        return invalid("invalid_schema")
    try:
        size = len(value.encode())
    except UnicodeEncodeError:
        return invalid("invalid_schema")
    if size > MAX_RESULT_FIELD_BYTES:
        return invalid("invalid_schema")
    return result


def progress(status: str) -> int:
    """How far a turn has come. It never goes back."""
    return 2 if status in TERMINAL_STATES else 1 if status == "cancelling" else 0


class JsonStore:
    def __init__(self, root: Path):
        self.root = root
        self.path = root / "runs.json"
        self.lock = threading.RLock()
        self.lock_path = root / RUNS_LOCK_NAME
        self._flock_fd: int | None = None
        self._flock_depth = 0
        self.data: dict[str, Any] = {
            "schema_version": SCHEMA_VERSION,
            "runs": {},
            "dispatches": {},
        }
        self._load()

    @contextlib.contextmanager
    def _txn(self):
        """Exclusive custody of runs.json: an OS file lock held across a
        re-read, the change and the atomic write. The kernel drops the lock
        when its holder exits or is killed, so a dead holder never blocks the
        next writer. No process republishes a stale cached map."""
        with self.lock:
            if self._flock_depth == 0:
                self.root.mkdir(parents=True, exist_ok=True, mode=0o700)
                fd = os.open(self.lock_path, os.O_RDWR | os.O_CREAT, 0o600)
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX)
                except BaseException:
                    os.close(fd)
                    raise
                self._flock_fd = fd
            self._flock_depth += 1
            try:
                if self._flock_depth == 1:
                    self._load()
                yield
            finally:
                self._flock_depth -= 1
                if self._flock_depth == 0:
                    fd, self._flock_fd = self._flock_fd, None
                    os.close(fd)  # closing releases the flock

    def _load(self) -> None:
        with self.lock:
            if not self.path.exists():
                return
            try:
                loaded = json.loads(self.path.read_text())
            except (OSError, json.JSONDecodeError) as error:
                raise PluginError(f"subagent state is unreadable: {error}") from error
            if not isinstance(loaded, dict):
                raise PluginError("unsupported subagent state schema")
            if loaded.get("schema_version") == LEGACY_SCHEMA_VERSION:
                # An old writer ignores the custody lock and can erase the
                # journal from its cached schema-1 snapshot. No host producer
                # fence / writer-exit proof exists yet, so do not adopt it.
                raise PluginError(
                    "schema-1 adoption is disabled until host quiescence and "
                    "legacy writer exit are proven; state was not changed"
                )
            if loaded.get("schema_version") != SCHEMA_VERSION:
                raise PluginError("unsupported subagent state schema")
            if not isinstance(loaded.get("runs"), dict) or not isinstance(
                loaded.get("dispatches"), dict
            ):
                raise PluginError("unsupported subagent state schema")
            self.data = loaded

    def get(self, run_id: str) -> dict[str, Any]:
        with self.lock:
            if not self._flock_depth:
                self._load()
            run = self.data["runs"].get(run_id)
            if run is None:
                raise PluginError(f"unknown run_id: {run_id}")
            return json.loads(json.dumps(run))

    def find(self, run_id: str) -> dict[str, Any] | None:
        with self.lock:
            if not self._flock_depth:
                self._load()
            run = self.data["runs"].get(run_id)
            return None if run is None else json.loads(json.dumps(run))

    def all(self) -> list[dict[str, Any]]:
        with self.lock:
            if not self._flock_depth:
                self._load()
            return json.loads(json.dumps(list(self.data["runs"].values())))

    def dispatches(self, phase: str | None = None) -> list[dict[str, Any]]:
        with self.lock:
            if not self._flock_depth:
                self._load()
            return json.loads(
                json.dumps(
                    [
                        dispatch
                        for dispatch in self.data["dispatches"].values()
                        if phase is None or dispatch.get("phase") == phase
                    ]
                )
            )

    def put(self, run: dict[str, Any]) -> dict[str, Any]:
        with self._txn():
            run = json.loads(json.dumps(run))
            run["updated_at"] = now_iso()
            self.data["runs"][run["run_id"]] = run
            self._prune_locked()
            self._write_locked()
            return json.loads(json.dumps(run))

    def publish_accepted(
        self, run: dict[str, Any], dispatch_id: str, expect_request: str | None = None
    ) -> None:
        """Publish the run and release its journal hold in one snapshot."""
        with self._txn():
            if expect_request is not None:
                current = self.data["runs"].get(run["run_id"])
                if current is None or current.get("request_id") != expect_request:
                    raise PluginError("dispatch predecessor changed before publication")
            run = json.loads(json.dumps(run))
            run["updated_at"] = now_iso()
            dispatch = self.data["dispatches"][dispatch_id]
            dispatch.update(
                phase="accepted", request_id=run["request_id"], updated_at=now_iso()
            )
            self.data["runs"][run["run_id"]] = run
            self._prune_locked()
            self._write_locked()

    def update(
        self, run_id: str, expect_request: str | None = None, **fields: Any
    ) -> dict[str, Any]:
        with self._txn():
            run = self.data["runs"].get(run_id)
            if run is None:
                raise PluginError(f"unknown run_id: {run_id}")
            # A watchdog thread can settle one turn while `send` starts the next.
            # State read for the older turn must not overwrite the newer one.
            if expect_request is not None and run.get("request_id") != expect_request:
                return json.loads(json.dumps(run))
            # Nor may what one thread read before another recorded a cancellation or an end.
            if expect_request is not None and progress(fields.get("status", run["status"])) < progress(run["status"]):
                return json.loads(json.dumps(run))
            # Polling an unchanged run must not rewrite and fsync the whole file.
            if all(key in run and run[key] == value for key, value in fields.items()):
                return json.loads(json.dumps(run))
            run.update(fields)
            run["updated_at"] = now_iso()
            self._write_locked()
            return json.loads(json.dumps(run))

    def record_dispatch(self, dispatch: dict[str, Any]) -> None:
        """Durably record a child turn before it is sent.

        Written and fsynced ahead of the POST, so a crash at any later point
        leaves proof that a turn may have reached the daemon. The exact request
        id is only known from the acknowledgement, which may never arrive.
        """
        with self._txn():
            self.data["dispatches"][dispatch["dispatch_id"]] = json.loads(json.dumps(dispatch))
            self._write_locked()

    def settle_dispatch(self, dispatch_id: str, **fields: Any) -> None:
        """Record the outcome of a sent dispatch: its acknowledged ids, or a
        durable unresolved hold."""
        with self._txn():
            dispatch = self.data["dispatches"].get(dispatch_id)
            if dispatch is None:
                return
            dispatch.update(fields)
            dispatch["updated_at"] = now_iso()
            # Refusals have no run to trigger finished-run retention. Bound
            # them separately without ever pruning unresolved evidence.
            refused = sorted(
                (item for item in self.data["dispatches"].values()
                 if item.get("phase") == "refused"),
                key=lambda item: item.get("updated_at", ""),
            )
            for item in refused[:max(0, len(refused) - MAX_RETAINED_REFUSALS)]:
                del self.data["dispatches"][item["dispatch_id"]]
            self._write_locked()

    def _prune_locked(self) -> None:
        """Drop the oldest finished runs beyond the retention bound. Active runs
        are never pruned; a pruned run's child session stays in the daemon. The
        journal keeps only the accepted record for each run's current request.
        Unresolved dispatch evidence is never deleted."""
        runs = self.data["runs"]
        dispatches = self.data["dispatches"]
        finished = [run for run in runs.values() if run.get("status") in TERMINAL_STATES]
        excess = len(finished) - MAX_RETAINED_RUNS
        finished.sort(key=lambda run: str(run.get("finished_at") or run.get("updated_at") or ""))
        for run in finished[:max(0, excess)]:
            del runs[run["run_id"]]
        for dispatch_id, dispatch in list(dispatches.items()):
            run = runs.get(dispatch.get("run_id"))
            # Refusals have their own independent retention budget.
            if dispatch.get("phase") in UNRESOLVED_PHASES or dispatch.get("phase") == "refused":
                continue
            if run is None or (
                dispatch.get("phase") == "accepted"
                and dispatch.get("request_id") != run.get("request_id")
            ):
                del dispatches[dispatch_id]

    def _write_locked(self) -> None:
        self.root.mkdir(parents=True, exist_ok=True, mode=0o700)
        encoded = (json.dumps(self.data, sort_keys=True, indent=2) + "\n").encode()
        write_state_file(self.path, encoded)


def write_state_file(path: Path, encoded: bytes) -> None:
    fd, temporary = tempfile.mkstemp(prefix=".runs.", dir=path.parent)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "wb") as output:
            output.write(encoded)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
        directory_fd = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


class DaemonClient:
    def __init__(self, base_url: str):
        self.base_url = base_url.rstrip("/")

    def request(
        self, method: str, path: str, body: dict[str, Any] | None = None, timeout: float = 10
    ) -> dict[str, Any]:
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(
            self.base_url + path,
            data=data,
            method=method,
            headers={"Accept": "application/json", "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                raw = response.read()
        except urllib.error.HTTPError as error:
            detail = error.read().decode(errors="replace")[:1000]
            raise PluginError(f"Ocean daemon HTTP {error.code}: {detail}") from error
        except (
            urllib.error.URLError,
            http.client.HTTPException,
            TimeoutError,
            OSError,
        ) as error:
            raise PluginError(f"Ocean daemon unavailable: {error}") from error
        try:
            value = json.loads(raw)
        except json.JSONDecodeError as error:
            raise PluginError("Ocean daemon returned invalid JSON") from error
        if not isinstance(value, dict):
            raise PluginError("Ocean daemon returned a non-object response")
        return value

    def _post_once(self, path: str, body: dict[str, Any], timeout: float) -> tuple[int, Any]:
        """Send one POST and return its status and decoded body.

        Exactly one attempt, no redirects, no retry. A daemon that is down, a
        reset connection or a timeout raises: none of them proves whether the
        request arrived, and the caller treats that as unknown.
        """
        data = json.dumps(body).encode()
        request = urllib.request.Request(
            self.base_url + path,
            data=data,
            method="POST",
            headers={"Accept": "application/json", "Content-Type": "application/json"},
        )

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *_args: Any, **_kwargs: Any) -> None:
                return None

        opener = urllib.request.build_opener(NoRedirect())
        try:
            with opener.open(request, timeout=timeout) as response:
                raw = response.read(MAX_DISPATCH_RESPONSE_BYTES + 1)
                status = response.status
        except urllib.error.HTTPError as error:
            # The status is the daemon's own answer. Its body may name the
            # refusal, and is read below from the error, and bounded.
            try:
                raw = error.read(MAX_DISPATCH_RESPONSE_BYTES + 1)
                status = error.code
            except Exception:
                raise PluginError(f"Ocean daemon HTTP {error.code}") from error
        except (
            urllib.error.URLError,
            http.client.HTTPException,
            TimeoutError,
            OSError,
        ) as error:
            raise PluginError(f"Ocean daemon unavailable: {error}") from error
        return status, self._decode(status, raw)

    @staticmethod
    def _decode(status: int, raw: bytes) -> Any:
        if len(raw) > MAX_DISPATCH_RESPONSE_BYTES:
            raise PluginError(f"Ocean daemon HTTP {status}: oversized response")
        try:
            return json.loads(raw)
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise PluginError(f"Ocean daemon HTTP {status}: unreadable response") from error

    def start_turn(
        self,
        prompt: str,
        cwd: str,
        session_id: str | None = None,
        model: str | None = None,
        decision_token: str | None = None,
        thinking_level: str | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "prompt": prompt,
            "cwd": cwd,
            "model_id": model,
            "thinking_level": thinking_level,
            "session_id": session_id,
            "client_type": "ocean-subagent",
            "agent": WORKER_AGENT,
            "advisor": {"enabled": False},
        }
        if decision_token:
            payload["decision_token"] = decision_token
        # Only set when given: the daemon distinguishes an omitted field from an
        # empty one, and `test_spawn_is_real_child_turn_and_completion_returns_output`
        # asserts an absent `thinking_level` reaches the daemon as absent.
        payload = {key: value for key, value in payload.items() if value is not None}
        # One attempt. The daemon's answer is the only evidence of what happened
        # to this POST; a lost reply proves nothing either way.
        status, response = self._post_once("/v1/agent/turns", payload, timeout=30)
        if not isinstance(response, dict):
            raise PluginError("Ocean daemon returned a non-object turn reply")
        if status == 202 and response.get("ok") is True:
            turn_id = canonical_uuid(response.get("turn_id"))
            session = canonical_uuid(response.get("session_id"))
            prefix = response.get("event_id_prefix")
            if turn_id is None or session is None:
                raise PluginError("subagent turn response omitted identifiers")
            if response.get("status") != "running":
                raise PluginError("subagent turn response did not confirm the turn is running")
            if prefix != turn_id[:8]:
                raise PluginError("subagent turn response carried a mismatched event prefix")
            if session_id is not None and session != canonical_uuid(session_id):
                raise PluginError("subagent turn response named another session")
            if response.get("error"):
                raise PluginError("subagent turn response carried an error")
        elif status in (429, 400, 409) and response.get("ok") is False:
            # The daemon gives these refusals before it registers a request, so
            # nothing is running. Any other status stays an unknown outcome.
            raise DispatchRefused(
                str(response.get("error") or "subagent turn was rejected")[:1000], status=status
            )
        else:
            raise PluginError(UNKNOWN_DISPATCH)
        return response

    def request_status(self, request_id: str) -> dict[str, Any] | None:
        requests = self.request("GET", "/v1/requests").get("requests")
        if not isinstance(requests, list):
            # Reading this as "no requests" would settle every active run as lost.
            raise PluginError("Ocean daemon returned no request list")
        for item in requests:
            if isinstance(item, dict) and item.get("request_id") == request_id:
                return item
        return None

    def session_detail(self, session_id: str) -> dict[str, Any]:
        quoted = urllib.parse.quote(session_id, safe="")
        # The newest messages are enough, and a long session is many MB.
        session = self.request("GET", f"/v1/sessions/{quoted}?limit=200").get("session")
        return session if isinstance(session, dict) else {}

    def worker_agent(self) -> dict[str, Any]:
        quoted = urllib.parse.quote(WORKER_AGENT, safe="")
        return self.request("GET", f"/v1/agents/{quoted}")

    def ready_model_ids(self) -> list[str]:
        models = self.request("GET", "/v1/models").get("models", [])
        return [
            item["id"]
            for item in (models if isinstance(models, list) else [])
            if isinstance(item, dict) and isinstance(item.get("id"), str) and item.get("ready", True)
        ]

    def pending_permissions(self) -> list[dict[str, Any]]:
        permissions = self.request("GET", "/v1/permissions").get("permissions")
        return [
            item
            for item in (permissions if isinstance(permissions, list) else [])
            if isinstance(item, dict)
        ]

    def decide_permission(
        self,
        permission_id: str,
        decision: str,
        decision_token: str,
        reason: str | None = None,
    ) -> dict[str, Any]:
        quoted = urllib.parse.quote(permission_id, safe="")
        body: dict[str, Any] = {
            "permission_id": permission_id,
            "decision": decision,
            "decision_token": decision_token,
        }
        if decision == "deny" and reason:
            body["reason"] = reason
        return self.request("POST", f"/v1/permissions/{quoted}/decision", body)

    def cancel(self, request_id: str) -> bool:
        """Ask the daemon to cancel a request.

        True when the daemon accepted and the request is now cancelling. False
        when it refused with `ok:false`, which it does for a request it does
        not know or that already finished. An acceptance is only the strict
        acknowledgement the daemon sends: `ok` exactly true, the same request
        id and `state` cancelling. Anything else is not an acknowledgement at
        all and is an error, so a malformed answer can neither mark a run
        cancelling nor settle it. A failed call carries no daemon response
        body, since the message reaches the parent model and the run's stored
        error.
        """
        quoted = urllib.parse.quote(request_id, safe="")
        try:
            response = self.request("POST", f"/v1/requests/{quoted}/cancel", {})
        except PluginError:
            raise PluginError("Ocean daemon cancellation request failed") from None
        ok = response.get("ok")
        if ok is False:
            return False
        if (
            ok is True
            and response.get("request_id") == request_id
            and response.get("state") == "cancelling"
        ):
            return True
        raise PluginError("Ocean daemon returned an invalid cancellation acknowledgement")


class Subagents:
    def __init__(self, client: DaemonClient, store: JsonStore):
        self.client = client
        self.store = store
        # Held by spawn and send from the capacity check through publishing the
        # accepted turn, so two admissions cannot both take the last slot or
        # both start a follow-up for one run. Lifecycle reads never take it.
        self.admission_lock = threading.Lock()
        self.watchdogs: set[tuple[str, str]] = set()
        self.watchdog_lock = threading.Lock()
        self.watchdog_attempts = WATCHDOG_ATTEMPTS
        self.watchdog_retry_seconds = WATCHDOG_RETRY_SECONDS
        for run in store.all():
            if run.get("status") in ACTIVE_STATES:
                self._start_watchdog(run["run_id"])

    def _held_dispatch(self, run_id: str) -> dict[str, Any] | None:
        """The unresolved dispatch that holds this run, if any."""
        return next(
            (
                dispatch
                for dispatch in self.store.dispatches()
                if dispatch.get("run_id") == run_id and dispatch.get("phase") in UNRESOLVED_PHASES
            ),
            None,
        )

    def _reconcile_held(self, run_id: str, dispatch: dict[str, Any]) -> dict[str, Any]:
        """Reconcile one unresolved dispatch against the daemon.

        An exact known request is observed: a terminal state settles the run,
        and an absent request settles it as `lost` from session truth, as today.
        A dispatch whose request id was never learned has no exact request to
        observe. Absence proves nothing, so it stays held: it is never settled
        from a guess, and never sent again.
        """
        request_id = dispatch.get("request_id")
        if request_id is None:
            return self._public(self.store.get(run_id))
        return self.refresh(run_id)

    def _require_worker_profile(self) -> None:
        """Refuse to start a child unless the fixed worker profile resolves.

        The daemon keeps every tool, including this plugin, for an agent without
        a tool allowlist, and adds the tools of an agent's subprocess
        capabilities after narrowing. Either would let a child delegate
        recursively, so the guard has to fail closed here.
        """
        response = self.client.worker_agent()
        if not response.get("ok"):
            detail = str(response.get("error") or "not found")[:300]
            raise PluginError(
                f"subagent worker profile `{WORKER_AGENT}` does not resolve in this daemon "
                f"({detail}); refusing to start a child with the full toolset. Run "
                "plugins/ocean-subagents/install.sh and restart the daemon."
            )
        agent = response.get("agent")
        agent = agent if isinstance(agent, dict) else {}
        config = agent.get("config")
        config = config if isinstance(config, dict) else {}
        allowlist = [
            name
            for source in (config.get("tools"), agent.get("tools"))
            for name in (source if isinstance(source, list) else [])
            if isinstance(name, str)
        ]
        if not allowlist:
            raise PluginError(
                f"subagent worker profile `{WORKER_AGENT}` has an empty tool allowlist, which "
                "the daemon treats as every tool; refusing to start a child that could delegate."
            )
        if any(name.startswith(SUBAGENT_TOOL_PREFIX) for name in allowlist):
            raise PluginError(
                f"subagent worker profile `{WORKER_AGENT}` allows subagent tools; refusing to "
                "start a child that could delegate."
            )
        if not ALWAYS_PRESENT_TOOLS.intersection(allowlist):
            raise PluginError(
                f"subagent worker profile `{WORKER_AGENT}` names no built-in tool the daemon "
                "always has; refusing to start a child that could delegate."
            )
        if config.get("subprocess_capability"):
            raise PluginError(
                f"subagent worker profile `{WORKER_AGENT}` binds subprocess capabilities, "
                "whose tools bypass the allowlist; refusing to start a child."
            )

    def _require_free_slot(self, starting: str | None = None) -> None:
        """Refuse a new child turn at the concurrency cap. Active runs are
        refreshed first so ones the daemon already finished or lost free their
        slot. `starting` is the run about to begin a new turn, if any. An
        unresolved dispatch holds a slot: the daemon may be running that turn
        now, and a guess either way could overrun the approved ceiling."""
        for existing in self.store.all():
            if existing.get("status") in ACTIVE_STATES:
                try:
                    self.refresh(existing["run_id"])
                except PluginError:
                    pass
        active = [
            run
            for run in self.store.all()
            if run.get("status") in ACTIVE_STATES and run["run_id"] != starting
        ]
        held = [
            dispatch
            for dispatch in self.store.dispatches()
            if dispatch.get("phase") in UNRESOLVED_PHASES and dispatch.get("run_id") != starting
        ]
        if len(active) + len(held) >= MAX_ACTIVE:
            raise PluginError(f"subagent concurrency limit reached ({MAX_ACTIVE})")

    def _prompt(self, task: str, role: str, result_format: str) -> str:
        prompt = (
            "You are a bounded Ocean subagent working for a parent Ocean session.\n"
            f"Role: {role}\n\n"
            f"Task:\n{task}\n\n"
            "Work directly on this task. Use only the tools exposed in this child session. "
            "Do not delegate, spawn subagents, or call ocean-subagent tools. Respect repository "
            "instructions and normal permission gates. "
        )
        if result_format == STRUCTURED_RESULT_FORMAT:
            success = json.dumps(
                {"version": WORKER_RESULT_VERSION, "kind": "success", "summary": "..."}
            )
            failure = json.dumps(
                {"version": WORKER_RESULT_VERSION, "kind": "failure", "message": "..."}
            )
            return (
                prompt + "Return exactly one JSON object, without Markdown fences or extra keys. "
                f"For success use {success} and include evidence and verification in the summary. "
                f"If you could not complete the task, use {failure} and explain why. "
                f"Keep the summary or message within {MAX_RESULT_FIELD_BYTES} UTF-8 bytes."
            )
        return (
            prompt + "When finished, return a concise result with evidence, changed files if any, "
            "verification performed, and residual risks."
        )

    def _dispatch(self, kind: str, run: dict[str, Any] | None, **inputs: Any) -> dict[str, Any]:
        """Send one child turn with a durable record at every step.

        The dispatch is written and fsynced before the POST. A recognised
        acknowledgement publishes the run and settles the dispatch as accepted.
        A pre-registration refusal releases it: nothing was registered. Anything
        else is unknown: the daemon may be running a turn whose id this plugin
        never learned. That dispatch stays an occupied, unresolved hold. It is
        never sent again, never settled from absence, and it holds a concurrency
        slot until an exact terminal observation or an explicit operator
        decision. This is at-least-once local metadata, not exactly-once.
        """
        run_id = run["run_id"] if run else str(uuid.uuid4())
        dispatch_id = str(uuid.uuid4())
        decision_token = secrets.token_urlsafe(48)
        now = now_iso()
        dispatch = {
            "dispatch_id": dispatch_id,
            "kind": kind,
            "run_id": run_id,
            "predecessor_request_id": run.get("request_id") if run else None,
            "decision_token": decision_token,
            "session_id": run.get("session_id") if run else None,
            "payload_digest": self._payload_digest(kind, run, inputs),
            "created_at": now,
            "updated_at": now,
            "phase": "prepared",
            "request_id": None,
        }
        self.store.record_dispatch(dispatch)
        try:
            response = self.client.start_turn(
                self._prompt(inputs["task"], inputs["role"], inputs.get("result_format", "text")),
                inputs["cwd"],
                session_id=dispatch["session_id"],
                model=inputs.get("model"),
                decision_token=decision_token,
                thinking_level=inputs.get("thinking_level"),
            )
        except DispatchRefused as error:
            # Registered nothing, so the hold is released once the refusal is
            # durable.
            self.store.settle_dispatch(
                dispatch_id, phase="refused", error=str(error)[:2000], status=error.status
            )
            raise
        except PluginError:
            # Unknown outcome: the reply was lost, unreadable or contradictory.
            # The dispatch stays exactly as it was prepared, as a durable hold
            # that a successor also finds and keeps.
            self.store.settle_dispatch(dispatch_id, phase="unresolved", error=UNKNOWN_DISPATCH)
            raise PluginError(UNKNOWN_DISPATCH) from None
        self._publish_accepted(dispatch, run, inputs, response)
        self._start_watchdog(run_id)
        return {**response, "run_id": run_id}

    def _publish_accepted(
        self,
        dispatch: dict[str, Any],
        run: dict[str, Any] | None,
        inputs: dict[str, Any],
        response: dict[str, Any],
    ) -> None:
        """Record an acknowledged turn as the run's own. An accepted spawn
        creates the run; an accepted send replaces the finished predecessor's
        current turn and appends its history, as before."""
        if run is None:
            now = now_iso()
            record = {
                "run_id": dispatch["run_id"],
                "task": inputs["task"],
                "role": inputs["role"],
                "cwd": inputs["cwd"],
                "model": inputs.get("model"),
                "thinking_level": inputs.get("thinking_level"),
                "permission_id": None,
                "reported_permission_id": None,
                "status": "running",
                "result_format": inputs.get("result_format", "text"),
                "turn_id": response["turn_id"],
                "request_id": response["turn_id"],
                "session_id": response["session_id"],
                "output": None,
                "error": None,
                "created_at": now,
                "updated_at": now,
                "started_at": now,
                "finished_at": None,
                "timeout_seconds": inputs.get("timeout_seconds"),
                "decision_token": dispatch["decision_token"],
                "turns": [
                    {
                        "turn_id": response["turn_id"],
                        "request_id": response["turn_id"],
                        "started_at": now,
                    }
                ],
            }
            self.store.publish_accepted(record, dispatch["dispatch_id"])
            return
        now = now_iso()
        turns = list(run.get("turns", []))
        turns.append(
            {
                "turn_id": response["turn_id"],
                "request_id": response["turn_id"],
                "started_at": now,
            }
        )
        record = dict(run)
        record.update(
            task=inputs["task"],
            status="running",
            turn_id=response["turn_id"],
            request_id=response["turn_id"],
            output=None,
            raw_output=None,
            result=None,
            error=None,
            started_at=now,
            finished_at=None,
            decision_token=dispatch["decision_token"],
            permission_id=None,
            turns=turns,
        )
        self.store.publish_accepted(
            record, dispatch["dispatch_id"], expect_request=run["request_id"]
        )

    @staticmethod
    def _payload_digest(kind: str, run: dict[str, Any] | None, inputs: dict[str, Any]) -> str:
        material = {
            "kind": kind,
            "cwd": inputs.get("cwd"),
            "task": inputs.get("task"),
            "role": inputs.get("role"),
            "model": inputs.get("model"),
            "thinking_level": inputs.get("thinking_level"),
            "result_format": inputs.get("result_format", "text"),
            "session_id": run.get("session_id") if run else None,
        }
        return hashlib.sha256(
            json.dumps(material, sort_keys=True, ensure_ascii=False).encode()
        ).hexdigest()

    def spawn(self, args: dict[str, Any]) -> dict[str, Any]:
        task = bounded_text(args.get("task"), "task", MAX_TASK_BYTES)
        role = bounded_text(args.get("role") or "general worker", "role", 200)
        model = bounded_text(args.get("model"), "model", 200, required=False)
        thinking_level = validate_thinking_level(args.get("thinking_level"))
        result_format = args.get("result_format", "text")
        if result_format not in ("text", STRUCTURED_RESULT_FORMAT):
            raise PluginError(f"result_format must be text or {STRUCTURED_RESULT_FORMAT}")
        cwd = validate_cwd(args.get("cwd"))
        timeout_seconds = validate_timeout(args.get("timeout_seconds"))
        assert task is not None and role is not None
        with self.admission_lock:
            self._require_free_slot()
            self._require_worker_profile()
            inputs = {
                "task": task,
                "role": role,
                "cwd": cwd,
                "model": model,
                "thinking_level": thinking_level,
                "result_format": result_format,
                "timeout_seconds": timeout_seconds,
            }
            response = self._dispatch("spawn", None, **inputs)
            return self._public(self.store.get(response["run_id"]))

    def refresh(self, run_id: str) -> dict[str, Any]:
        run_id = bounded_text(run_id, "run_id", 100)
        assert run_id is not None
        run = self.store.get(run_id)
        if run["status"] in TERMINAL_STATES:
            # A finished turn cannot change again; `send` starts a new one. A
            # run settled while its session could not be read may still have
            # output to collect.
            if run.get("result_format") == STRUCTURED_RESULT_FORMAT:
                pending = run.get("raw_output") is None and run.get("result") is None
            else:
                pending = run["status"] in ("completed", "lost") and run.get("output") is None
            if pending:
                fields = self._read_output_fields(run, run["status"])
                if fields:
                    run = self.store.update(run_id, expect_request=run["request_id"], **fields)
            return self._public(run)
        # Re-arm the elapsed-time ceiling if an earlier watchdog gave up. A
        # cancellation already in flight is not asked for again on every poll.
        if run["status"] != "cancelling":
            self._start_watchdog(run_id)
        request = self.client.request_status(run["request_id"])
        if request is None:
            return self._settle_untracked(run)
        status = REQUEST_STATE_MAP.get(str(request.get("state")), run["status"])
        fields: dict[str, Any] = {
            "status": status,
            "permission_id": request.get("permission_id")
            if status == "waiting_for_permission"
            else None,
        }
        if status != "waiting_for_permission" and run.get("reported_permission_id"):
            # The daemon reuses one permission id for an identical tool call.
            # Forgetting the report once the prompt is gone lets a repeat of
            # the same call be reported again.
            fields["reported_permission_id"] = None
        message = request.get("message")
        if status == "failed":
            fields["error"] = self._failure_detail(str(message or "subagent turn failed"))
        if status in TERMINAL_STATES:
            fields["finished_at"] = request.get("finished_at") or now_iso()
            if status == "completed" or run.get("result_format") == STRUCTURED_RESULT_FORMAT:
                fields.update(self._read_output_fields(run, status))
        if status == "completed":
            fields["error"] = None
        run = self.store.update(run_id, expect_request=run["request_id"], **fields)
        return self._public(run)

    def _read_output_fields(self, run: dict[str, Any], status: str) -> dict[str, Any]:
        try:
            session = self.client.session_detail(run["session_id"])
        except PluginError:
            # Settle anyway and retry collection on a later refresh.
            return {}
        return self._output_fields(run, status, session)

    @staticmethod
    def _output_fields(
        run: dict[str, Any], status: str, session: dict[str, Any]
    ) -> dict[str, Any]:
        if run.get("result_format") != STRUCTURED_RESULT_FORMAT:
            text = last_assistant_text(session)
            if text is None:
                return {}
            prefix, truncated = bounded_output(text.strip())
            return {"output": prefix + "\n[output truncated]" if truncated else text}

        completed = status == "completed"
        final_text = last_assistant_text(session, final_only=True) if completed else None
        # Keep earlier text from this turn for diagnostics if it ended on a
        # tool row. Only the final assistant reply can validate as a result.
        raw_text = final_text if final_text is not None else last_assistant_text(session)
        prefix, truncated = bounded_output(raw_text) if raw_text is not None else (None, False)
        fields: dict[str, Any] = {"result": None}
        if completed:
            fields["result"] = validate_worker_result(
                prefix if final_text is not None else None,
                final_text is not None and truncated,
            )
        if prefix is not None:
            fields["raw_output"] = {"text": prefix, "truncated": truncated}
        return fields

    def _settle_untracked(self, run: dict[str, Any], grace: bool = True) -> dict[str, Any]:
        """Settle an active run whose request the daemon no longer lists.

        The request registry is in memory and evicts finished entries, so an
        absent request means the daemon restarted or the turn finished long ago.
        Leaving such a run active would hold a concurrency slot forever.
        """
        if run["status"] in TERMINAL_STATES:
            return self._public(run)
        if grace:
            age = dt.datetime.now(dt.timezone.utc) - parse_iso(run["started_at"])
            if age.total_seconds() < LOST_GRACE_SECONDS:
                return self._public(run)
        try:
            session = self.client.session_detail(run["session_id"])
        except PluginError:
            # Settle regardless: the slot must be released. A later refresh
            # collects the output once the session can be read.
            session = {}
        active_requests = session.get("active_requests")
        if isinstance(active_requests, list) and run["request_id"] in active_requests:
            return self._public(run)
        # Keep what was already recorded, such as the elapsed-time ceiling.
        earlier = run.get("error")
        error = LOST_ERROR if not earlier else f"{LOST_ERROR} Earlier: {earlier}"
        run = self.store.update(
            run["run_id"],
            expect_request=run["request_id"],
            status="lost",
            permission_id=None,
            error=error[:2000],
            finished_at=now_iso(),
            **self._output_fields(run, "lost", session),
        )
        return self._public(run)

    def _failure_detail(self, message: str) -> str:
        if "failed to resolve model" not in message:
            return message[:2000]
        # `send` reuses this run's model, so the way out is a new spawn.
        hint = " Spawn again without `model` to use the daemon's current model"
        try:
            ready = self.client.ready_model_ids()
        except PluginError:
            ready = []
        if ready:
            hint += ", or with a ready catalog id: " + ", ".join(ready[:40])
        return (message.rstrip(". ") + "." + hint + ".")[:2000]

    def wait(self, args: dict[str, Any]) -> dict[str, Any]:
        run_id = bounded_text(args.get("run_id"), "run_id", 100)
        raw_timeout = args.get("timeout_seconds", 20)
        if isinstance(raw_timeout, bool) or not isinstance(raw_timeout, (int, float)):
            raise PluginError("timeout_seconds must be a number")
        timeout = max(0.0, min(float(raw_timeout), 20.0))
        deadline = time.monotonic() + timeout
        assert run_id is not None
        while True:
            result = self.refresh(run_id)
            if result["status"] in TERMINAL_STATES or time.monotonic() >= deadline:
                return result
            # A permission prompt needs the parent's attention now, so the
            # first wait to see it returns at once. A prompt already reported
            # does not, so repeated waits cannot spin.
            if result["status"] == "waiting_for_permission" and self._report_permission(run_id):
                return result
            time.sleep(min(0.5, max(0.0, deadline - time.monotonic())))

    def _report_permission(self, run_id: str) -> bool:
        """Mark the run's pending permission prompt as reported to the parent.
        True when it had not been reported before."""
        run = self.store.get(run_id)
        pending = run.get("permission_id") or "pending"
        if run.get("status") != "waiting_for_permission" or pending == run.get(
            "reported_permission_id"
        ):
            return False
        self.store.update(
            run_id, expect_request=run["request_id"], reported_permission_id=pending
        )
        return True

    def send(self, args: dict[str, Any]) -> dict[str, Any]:
        run_id = bounded_text(args.get("run_id"), "run_id", 100)
        message = bounded_text(args.get("message"), "message", MAX_TASK_BYTES)
        assert run_id is not None and message is not None
        with self.admission_lock:
            current = self.refresh(run_id)
            if current["status"] not in TERMINAL_STATES:
                raise PluginError("subagent still has an active turn")
            run = self.store.get(run_id)
            self._require_free_slot(starting=run_id)
            self._require_worker_profile()
            if self._held_dispatch(run_id) is not None:
                raise PluginError(UNKNOWN_DISPATCH)
            self._dispatch(
                "send", run, task=message, role=run["role"], cwd=run["cwd"],
                model=run.get("model"), thinking_level=run.get("thinking_level"),
                timeout_seconds=run.get("timeout_seconds"),
                result_format=run.get("result_format", "text"),
            )
            return self._public(self.store.get(run_id))

    def permissions(self, args: dict[str, Any]) -> dict[str, Any]:
        run_id = bounded_text(args.get("run_id"), "run_id", 100)
        assert run_id is not None
        # Refresh first, then list: a prompt raised in between is then in the
        # list, so nothing is marked reported that this response does not show.
        status = self.refresh(run_id)["status"]
        run = self.store.get(run_id)
        pending = [
            permission
            for permission in self.client.pending_permissions()
            if permission.get("request_id") == run["request_id"]
            and permission.get("session_id") == run["session_id"]
        ]
        if pending:
            self._report_permission(run_id)
        return {
            "run_id": run_id,
            "status": status,
            "permissions": pending,
        }

    def decide(self, args: dict[str, Any]) -> dict[str, Any]:
        run_id = bounded_text(args.get("run_id"), "run_id", 100)
        permission_id = bounded_text(args.get("permission_id"), "permission_id", 100)
        expected_tool = bounded_text(args.get("expected_tool"), "expected_tool", 300)
        decision = bounded_text(args.get("decision"), "decision", 30)
        reason = bounded_text(args.get("reason"), "reason", 1000, required=False)
        assert run_id is not None and permission_id is not None
        assert expected_tool is not None and decision is not None
        if decision not in {"allow", "allow_session", "deny"}:
            raise PluginError("decision must be allow, allow_session, or deny")
        run = self.store.get(run_id)
        permission = next(
            (
                item
                for item in self.client.pending_permissions()
                if item.get("permission_id") == permission_id
            ),
            None,
        )
        if permission is None:
            raise PluginError("permission is not pending")
        if permission.get("request_id") != run["request_id"] or permission.get(
            "session_id"
        ) != run["session_id"]:
            raise PluginError("permission does not belong to this subagent run")
        if permission.get("tool") != expected_tool:
            raise PluginError("expected_tool does not match daemon permission truth")
        response = self.client.decide_permission(
            permission_id, decision, run["decision_token"], reason
        )
        if response.get("ok"):
            # Answered: the next prompt is new even if the daemon reuses the id.
            self.store.update(
                run_id, expect_request=run["request_id"], reported_permission_id=None
            )
        return {
            "run_id": run_id,
            "permission_id": permission_id,
            "decision": decision,
            "ok": bool(response.get("ok")),
            "message": response.get("message"),
        }

    def cancel(self, args: dict[str, Any]) -> dict[str, Any]:
        run_id = bounded_text(args.get("run_id"), "run_id", 100)
        assert run_id is not None
        run = self.store.get(run_id)
        if run["status"] in TERMINAL_STATES:
            return self._public(run)
        if self._request_cancel(run):
            run = self.store.update(run_id, expect_request=run["request_id"], status="cancelling")
            return self._public(run)
        return self._public(self.store.get(run_id))

    def _request_cancel(self, run: dict[str, Any]) -> bool:
        """Ask the daemon to cancel this run's turn. True when a cancellation is
        now in flight. The daemon answers HTTP 200 `ok:false` for a request it
        does not know or that already finished; neither can ever reach
        `cancelled`, so the run is settled from daemon truth instead. An
        acknowledgement that is neither acceptance nor refusal raises and
        leaves the run as it was."""
        if self.client.cancel(run["request_id"]):
            return True
        try:
            request = self.client.request_status(run["request_id"])
            if request is None:
                self._settle_untracked(run, grace=False)
            else:
                self.refresh(run["run_id"])
        except PluginError:
            # Refusal reconciliation is part of cancellation too: neither the
            # parent tool response nor watchdog state may contain HTTP bodies.
            raise PluginError("Ocean daemon cancellation reconciliation failed") from None
        return False

    def list_runs(self, args: dict[str, Any]) -> dict[str, Any]:
        active_only = args.get("active_only", False)
        if not isinstance(active_only, bool):
            raise PluginError("active_only must be a boolean")
        runs = self.store.all()
        for run in list(runs):
            if run.get("status") in ACTIVE_STATES:
                try:
                    self.refresh(run["run_id"])
                except PluginError:
                    pass
        runs = self.store.all()
        if active_only:
            runs = [run for run in runs if run.get("status") in ACTIVE_STATES]
        runs.sort(key=lambda run: run.get("created_at", ""), reverse=True)
        return {
            "runs": [
                {
                    key: run.get(key)
                    for key in (
                        "run_id",
                        "role",
                        "status",
                        "turn_id",
                        "session_id",
                        "created_at",
                        "updated_at",
                    )
                }
                for run in runs[:100]
            ]
        }

    def _start_watchdog(self, run_id: str) -> None:
        run = self.store.get(run_id)
        request_id = run["request_id"]
        key = (run_id, request_id)
        with self.watchdog_lock:
            if key in self.watchdogs:
                return
            self.watchdogs.add(key)

        def watch() -> None:
            try:
                started = parse_iso(run["started_at"])
                deadline = started + dt.timedelta(seconds=run["timeout_seconds"])
                remaining = (deadline - dt.datetime.now(dt.timezone.utc)).total_seconds()
                if remaining > 0:
                    time.sleep(remaining)
                # The daemon launches plugins before its listener binds, and a
                # restart can outlast one attempt, so a single failed call must
                # not leave an overdue run active for good.
                # If every attempt fails the thread ends; `refresh` re-arms it.
                for attempt in range(self.watchdog_attempts):
                    try:
                        current_run = self.store.find(run_id)
                        if (
                            current_run is None
                            or current_run.get("request_id") != request_id
                            or current_run.get("status") not in ACTIVE_STATES
                        ):
                            return
                        current = self.refresh(run_id)
                        latest = self.store.get(run_id)
                        if (
                            current["status"] in ACTIVE_STATES
                            and current["status"] != "cancelling"
                            and latest.get("request_id") == request_id
                            and self._request_cancel(latest)
                        ):
                            self.store.update(
                                run_id,
                                expect_request=request_id,
                                status="cancelling",
                                error="elapsed-time ceiling reached; cancellation requested",
                            )
                        return
                    except PluginError as error:
                        failed_run = self.store.find(run_id)
                        if failed_run is None:
                            return
                        # Keep an earlier reason, such as the ceiling notice a
                        # restart inherits, over this attempt's connection error.
                        if not failed_run.get("error"):
                            self.store.update(
                                run_id, expect_request=request_id, error=str(error)[:2000]
                            )
                    except Exception as error:  # one bad response must not end the watchdog
                        print(
                            f"ocean-subagents watchdog error: {error}",
                            file=sys.stderr,
                            flush=True,
                        )
                    if attempt + 1 < self.watchdog_attempts:
                        time.sleep(self.watchdog_retry_seconds)
            finally:
                with self.watchdog_lock:
                    self.watchdogs.discard(key)

        threading.Thread(target=watch, name=f"subagent-{run_id[:8]}", daemon=True).start()

    @staticmethod
    def _public(run: dict[str, Any]) -> dict[str, Any]:
        public = {
            key: run.get(key)
            for key in (
                "run_id",
                "role",
                "status",
                "turn_id",
                "session_id",
                "output",
                "error",
                "created_at",
                "updated_at",
                "finished_at",
            )
        }
        if run.get("result_format") == STRUCTURED_RESULT_FORMAT:
            public.update(
                result_format=STRUCTURED_RESULT_FORMAT,
                raw_output=run.get("raw_output"),
                result=run.get("result") if run["status"] == "completed" else None,
            )
        return public

    def invoke(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        if not isinstance(args, dict):
            raise PluginError("tool arguments must be an object")
        if name == "spawn":
            return self.spawn(args)
        if name == "status":
            return self.refresh(str(args.get("run_id", "")))
        if name == "wait":
            return self.wait(args)
        if name == "send":
            return self.send(args)
        if name == "permissions":
            return self.permissions(args)
        if name == "decide":
            return self.decide(args)
        if name == "cancel":
            return self.cancel(args)
        if name == "list":
            return self.list_runs(args)
        raise PluginError(f"unknown tool: {name}")


def rpc_error(message_id: Any, code: int, message: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": message_id,
        "error": {"code": code, "message": message},
    }


def serve(manager: Subagents) -> int:
    for raw in sys.stdin:
        if not raw.strip():
            continue
        try:
            message = json.loads(raw)
        except json.JSONDecodeError:
            continue
        message_id = message.get("id")
        if message_id is None:
            continue
        try:
            method = message.get("method")
            if method == "list_tools":
                result = {"tools": TOOLS}
            elif method == "invoke_tool":
                params = message.get("params")
                if not isinstance(params, dict):
                    raise PluginError("invoke_tool params must be an object")
                result = manager.invoke(str(params.get("name", "")), params.get("args", {}))
            else:
                response = rpc_error(message_id, -32601, f"method not found: {method}")
                print(json.dumps(response, separators=(",", ":")), flush=True)
                continue
            response = {"jsonrpc": "2.0", "id": message_id, "result": result}
        except PluginError as error:
            response = rpc_error(message_id, -32602, str(error))
        except Exception as error:  # keep one malformed call from killing the plugin
            print(f"ocean-subagents internal error: {error}", file=sys.stderr, flush=True)
            response = rpc_error(message_id, -32603, "internal plugin error")
        print(json.dumps(response, separators=(",", ":")), flush=True)
    return 0


def require_daemon_stopped(url: str) -> None:
    # A listening port is enough to refuse, even if /health would fail.
    # Only a refused TCP connection counts as offline.
    try:
        endpoint = urllib.parse.urlsplit(url)
        if endpoint.scheme not in ("http", "https") or not endpoint.hostname:
            raise ValueError
        port = endpoint.port
        if port is None:
            port = 443 if endpoint.scheme == "https" else 80
        if port == 0:
            raise ValueError
        addresses = socket.getaddrinfo(endpoint.hostname, port, type=socket.SOCK_STREAM)
        for family, kind, protocol, _, address in addresses:
            with socket.socket(family, kind, protocol) as connection:
                connection.settimeout(1)
                try:
                    connection.connect(address)
                except ConnectionRefusedError:
                    continue
                raise PluginError("Ocean daemon port is listening; stop the daemon before migrating")
    except (OSError, ValueError) as error:
        raise PluginError("could not confirm the Ocean daemon port is offline") from error


def require_no_other_plugin() -> None:
    try:
        processes = subprocess.check_output(
            ["ps", "-axww", "-o", "pid=", "-o", "comm=", "-o", "command="],
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        for line in processes.splitlines():
            pid, executable, command = line.split(None, 2)
            if int(pid) == os.getpid():
                continue
            name = os.path.basename(executable)
            # Linux may truncate the executable name to 15 bytes. Limit the
            # argv check to Python so shell scripts mentioning the path do not
            # appear to be plugin processes.
            if name in (b"ocean-subagents", b"ocean-subagents.py") or (
                re.fullmatch(rb"(?:python|pypy)(?:[0-9.]+)?[a-z]*", name)
                and re.search(rb"(?:^|[\s/])ocean-subagents\.py(?:\s|$)", command)
            ):
                raise PluginError("another ocean-subagents.py process is running; wait for it to exit")
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise PluginError("could not inspect running processes for ocean-subagents.py") from error


def migrate_legacy_state(root: Path, url: str) -> None:
    require_daemon_stopped(url)
    require_no_other_plugin()
    path = root / "runs.json"
    if not path.exists():
        return
    # Use the same lock as normal state transactions. Legacy writers may ignore
    # it, so the stopped supervisor and process check are still required.
    fd = os.open(root / RUNS_LOCK_NAME, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise PluginError("subagent state lock is held; retry after its owner exits") from error
        original = path.read_bytes()
        data = json.loads(original)
        if not isinstance(data, dict) or not isinstance(data.get("runs"), dict):
            raise PluginError("unsupported subagent state schema")
        if data.get("schema_version") == SCHEMA_VERSION and isinstance(data.get("dispatches"), dict):
            return
        if data.get("schema_version") != LEGACY_SCHEMA_VERSION:
            raise PluginError("unsupported subagent state schema")
        stamp = now_iso()
        for run in data["runs"].values():
            if not isinstance(run, dict) or not isinstance(run.get("status"), str):
                raise PluginError("unsupported legacy subagent run")
            if run["status"] not in TERMINAL_STATES:
                run.update(status="lost", permission_id=None, finished_at=stamp, updated_at=stamp)
                earlier = run.get("error")
                run["error"] = (f"{LOST_ERROR} Earlier: {earlier}" if earlier else LOST_ERROR)[:2000]
        data.update(schema_version=SCHEMA_VERSION, dispatches={})
        encoded = (json.dumps(data, sort_keys=True, indent=2) + "\n").encode()
        timestamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        backup = root / f"runs.json.schema-1.{timestamp}.{uuid.uuid4().hex}.bak"
        write_state_file(backup, original)
        write_state_file(path, encoded)
    finally:
        os.close(fd)


def build_manager() -> Subagents:
    url = os.environ.get("OCEAN_DAEMON_URL", DEFAULT_DAEMON_URL)
    return Subagents(DaemonClient(url), JsonStore(state_root()))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="validate startup and print tool names")
    mode.add_argument(
        "--migrate-legacy-state", action="store_true", help="migrate schema-1 runs with the daemon stopped"
    )
    args = parser.parse_args(argv)
    if args.migrate_legacy_state:
        try:
            migrate_legacy_state(state_root(), os.environ.get("OCEAN_DAEMON_URL", DEFAULT_DAEMON_URL))
        except PluginError as error:
            print(f"ocean-subagents migration refused: {error}", file=sys.stderr)
            return 1
        except (OSError, ValueError):
            print("ocean-subagents migration failed while reading or writing state", file=sys.stderr)
            return 1
        return 0
    if args.check:
        # Prove the state file is readable without starting watchdogs: a check
        # must never issue a cancellation against a live daemon.
        JsonStore(state_root())
        print(json.dumps({"ok": True, "tools": [tool["name"] for tool in TOOLS]}))
        return 0
    return serve(build_manager())


if __name__ == "__main__":
    raise SystemExit(main())
