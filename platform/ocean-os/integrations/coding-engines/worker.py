#!/usr/bin/env python3
"""Bounded synchronous native coding-CLI helper (Grok Build, Cursor agent).

`worker.py discover` reports which native CLIs resolve (never executes them).
`worker.py run --engine ... --cwd ABS --timeout-seconds N [--mode ask|edit]`
reads the instruction from stdin and prints exactly one JSON envelope.
Exit 0 means the native process exited and its final result was recognized; it
does not prove a task, patch or review succeeded.
"""
from __future__ import annotations

import argparse
import json
import os
import selectors
import signal
import subprocess
import sys
import threading
import time

SCHEMA = "ocean.coding-engine-worker.v1"
MAX_INSTRUCTION_BYTES = 12 * 1024
MAX_TEXT_BYTES = 12 * 1024
MAX_CAPTURE_BYTES = 1024 * 1024
MIN_TIMEOUT, MAX_TIMEOUT = 5, 300
KILL_GRACE_SECONDS = 1.0
EXIT_GRACE_SECONDS = 0.25
ENGINES = {"grok-build": "grok", "cursor": "cursor"}
PROVENANCE = {
    "source": "native-cli-final-json-result",
    "semantic_success_proven": False,
    "remote_cancellation_proven": False,
}


class RequestError(Exception):
    pass


def _under(path: str, root: str) -> bool:
    return path == root or path.startswith(root.rstrip(os.sep) + os.sep)


def sanitized_path_dirs(cwd: str) -> list[str]:
    """Absolute, deduplicated PATH directories that are not the target cwd or inside it.

    After the caller's PATH, the documented user install prefix $HOME/.local/bin is
    appended as the only fallback, and only if it is an existing absolute directory
    outside the target cwd. No other host paths are guessed.
    """
    root = os.path.realpath(cwd)
    home = os.environ.get("HOME", "")
    fallback = os.path.join(home, ".local", "bin") if os.path.isabs(home) and "\0" not in home else ""
    candidates = os.environ.get("PATH", "").split(os.pathsep)
    if fallback and os.path.isdir(fallback):
        candidates.append(fallback)
    dirs: list[str] = []
    for entry in candidates:
        if not entry or not os.path.isabs(entry) or "\0" in entry:
            continue
        if _under(os.path.realpath(entry), root) or entry in dirs:
            continue
        dirs.append(entry)
    return dirs


def resolve_binary(name: str, dirs: list[str], root: str | None = None) -> str | None:
    """First executable on dirs whose real target is not inside the project root."""
    real_root = os.path.realpath(root) if root else None
    for directory in dirs:
        candidate = os.path.join(directory, name)
        if not (os.path.isfile(candidate) and os.access(candidate, os.X_OK)):
            continue
        if real_root and _under(os.path.realpath(candidate), real_root):
            continue
        return candidate
    return None


def discover() -> dict:
    dirs = sanitized_path_dirs(os.getcwd())
    engines = []
    for engine, binary in ENGINES.items():
        found = resolve_binary(binary, dirs, os.getcwd())
        engines.append({"engine": engine, "binary": binary, "available": found is not None, "path": found})
    return {"schema": SCHEMA, "command": "discover", "engines": engines}


def build_argv(engine: str, binary: str, cwd: str, instruction: str, mode: str) -> list[str]:
    if engine == "grok-build":
        argv = [binary, "--no-auto-update", "--cwd", cwd, "--output-format", "json", "--max-turns", "12"]
        if mode == "ask":
            argv += ["--permission-mode", "plan"]
        return argv + ["--single", instruction]
    argv = [binary, "agent", "--print", "--output-format", "json", "--workspace", cwd]
    if mode == "ask":
        argv += ["--mode", "ask"]
    return argv + [instruction]


def validate_request(engine: str, cwd: str, instruction: bytes, timeout: int, mode: str) -> tuple[str, str]:
    if engine not in ENGINES:
        raise RequestError("unknown engine")
    if mode not in ("ask", "edit"):
        raise RequestError("mode must be ask or edit")
    if not MIN_TIMEOUT <= timeout <= MAX_TIMEOUT:
        raise RequestError(f"timeout must be {MIN_TIMEOUT}..{MAX_TIMEOUT} seconds")
    if not cwd or "\0" in cwd or not os.path.isabs(cwd) or not os.path.isdir(cwd):
        raise RequestError("cwd must be an absolute existing directory")
    if len(instruction) > MAX_INSTRUCTION_BYTES:
        raise RequestError("instruction exceeds 12 KiB")
    try:
        text = instruction.decode("utf-8")
    except UnicodeDecodeError:
        raise RequestError("instruction must be UTF-8") from None
    if not text.strip() or "\0" in text:
        raise RequestError("instruction must be nonempty text without NUL")
    if text.lstrip().startswith("-"):
        raise RequestError("instruction must not begin with '-'")
    return os.path.realpath(cwd), text


def truncate_text(text: str) -> tuple[str, bool]:
    raw = text.encode("utf-8")
    if len(raw) <= MAX_TEXT_BYTES:
        return text, False
    return raw[:MAX_TEXT_BYTES].decode("utf-8", errors="ignore"), True


def parse_result(stdout: bytes) -> str | None:
    """Return final assistant text only for a recognized successful result envelope."""
    try:
        doc = json.loads(stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError):
        return None
    if not isinstance(doc, dict) or doc.get("type") != "result":
        return None
    if not isinstance(doc.get("result"), str) or doc.get("is_error", False) is not False:
        return None
    if "subtype" in doc and doc["subtype"] != "success":
        return None
    try:
        doc["result"].encode("utf-8")
    except UnicodeEncodeError:
        return None
    return doc["result"]


def _signal_group(pgid: int, sig: int) -> None:
    try:
        os.killpg(pgid, sig)
    except (ProcessLookupError, PermissionError):
        pass


def _group_alive(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def stop_group(proc: subprocess.Popen) -> None:
    """TERM the owned process group (even if the leader already exited), KILL after
    the grace period, then reap the leader. Only the group this worker created is signaled."""
    pgid = proc.pid
    _signal_group(pgid, signal.SIGTERM)
    end = time.monotonic() + KILL_GRACE_SECONDS
    while time.monotonic() < end:
        if proc.poll() is not None and not _group_alive(pgid):
            break
        time.sleep(0.02)
    if proc.poll() is None or _group_alive(pgid):
        _signal_group(pgid, signal.SIGKILL)
    proc.wait()


def _envelope(engine: str, mode: str, status: str, started: float, **extra) -> dict:
    out = {
        "schema": SCHEMA,
        "command": "run",
        "engine": engine,
        "mode": mode,
        "status": status,
        "exit_code": None,
        "signal": None,
        "elapsed_ms": int((time.monotonic() - started) * 1000),
        "text": None,
        "text_truncated": False,
        "provenance": dict(PROVENANCE),
    }
    out.update(extra)
    return out


def run_engine(engine: str, cwd: str, instruction: bytes, timeout: int, mode: str = "edit",
               cancel: threading.Event | None = None) -> dict:
    started = time.monotonic()
    try:
        real_cwd, text = validate_request(engine, cwd, instruction, timeout, mode)
    except RequestError as exc:
        return _envelope(engine, mode, "invalid_request", started, error=str(exc))
    dirs = sanitized_path_dirs(real_cwd)
    binary = resolve_binary(ENGINES[engine], dirs, real_cwd)
    if binary is None:
        return _envelope(engine, mode, "cli_missing", started)
    env = dict(os.environ)
    env["PATH"] = os.pathsep.join(dirs)
    argv = build_argv(engine, binary, real_cwd, text, mode)
    try:
        proc = subprocess.Popen(argv, cwd=real_cwd, env=env, shell=False, close_fds=True,
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, start_new_session=True)
    except OSError:
        return _envelope(engine, mode, "spawn_failed", started)

    cancel = cancel or threading.Event()
    deadline = started + timeout
    stdout = bytearray()
    total = 0
    stopped = None
    clean = False
    sel = None
    exit_seen = None
    try:
        sel = selectors.DefaultSelector()
        sel.register(proc.stdout, selectors.EVENT_READ, "out")
        sel.register(proc.stderr, selectors.EVENT_READ, "err")
        while True:
            now = time.monotonic()
            if cancel.is_set():
                stopped = "cancelled"
            elif now >= deadline:
                stopped = "timeout"
            if stopped:
                break
            exited = proc.poll() is not None
            if exited and exit_seen is None:
                exit_seen = now
            if exited and not sel.get_map():
                clean = True
                break
            if exited and now - exit_seen > EXIT_GRACE_SECONDS:
                stopped = "background_unresolved"  # descendants still hold the pipes
                break
            if not sel.get_map():  # pipes closed but the process keeps running
                time.sleep(0.05)
                continue
            for key, _ in sel.select(0.05):
                chunk = os.read(key.fileobj.fileno(), 65536)
                if not chunk:
                    sel.unregister(key.fileobj)
                    continue
                total += len(chunk)
                if key.data == "out":
                    stdout += chunk
                if total > MAX_CAPTURE_BYTES:
                    stopped = "output_limit"
                    break
            if stopped:
                break
    except (OSError, ValueError):
        stopped = "monitor_failed"
    finally:
        if sel is not None:
            sel.close()
        if not clean:  # stop reason or unexpected monitor exception: never wait forever
            stop_group(proc)
        for pipe in (proc.stdout, proc.stderr):
            pipe.close()

    if stopped:
        extra = {"exit_code": proc.returncode} if stopped == "background_unresolved" and proc.returncode >= 0 else {}
        return _envelope(engine, mode, stopped, started, **extra)
    rc = proc.returncode
    code, sig = (rc, None) if rc >= 0 else (None, -rc)
    if rc != 0:
        return _envelope(engine, mode, "native_failed", started, exit_code=code, signal=sig)
    result = parse_result(bytes(stdout))
    if result is None:
        return _envelope(engine, mode, "result_unrecognized", started, exit_code=0)
    shown, cut = truncate_text(result)
    return _envelope(engine, mode, "process_exited", started, exit_code=0, text=shown, text_truncated=cut)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("discover")
    run = sub.add_parser("run")
    run.add_argument("--engine", required=True, choices=sorted(ENGINES))
    run.add_argument("--cwd", required=True)
    run.add_argument("--timeout-seconds", required=True, type=int)
    run.add_argument("--mode", choices=("ask", "edit"), default="edit")
    args = parser.parse_args(argv)

    if args.command == "discover":
        print(json.dumps(discover()))
        return 0

    instruction = sys.stdin.buffer.read(MAX_INSTRUCTION_BYTES + 1)
    cancel = threading.Event()
    previous = {}
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        previous[sig] = signal.signal(sig, lambda _s, _f: cancel.set())
    try:
        envelope = run_engine(args.engine, args.cwd, instruction, args.timeout_seconds, args.mode, cancel)
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    print(json.dumps(envelope))
    return 0 if envelope["status"] == "process_exited" else 1


if __name__ == "__main__":
    sys.exit(main())
