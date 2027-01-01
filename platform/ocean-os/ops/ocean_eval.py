#!/usr/bin/env python3
"""Run pinned coding evaluations through a disposable Ocean daemon."""

import argparse
import contextlib
from decimal import Decimal, InvalidOperation
import fcntl
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import queue
import re
import secrets
import select
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid

# `-I` leaves the script's own folder out.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import score
import search_count
import stand_in


FIXTURES = Path(__file__).resolve().with_name("eval-fixtures")
MODELS = {
    "scripted": ("openai-compatible/qa01-scripted",),
    "fake": ("fake-ok",),
}
PROFILES = ("cli", "tui", "acp-zed", "surface-web")
SEARCH_ENGINES = ("classic", "native")
# The daemon runs these without asking for permission.
READ_ONLY_TOOLS = ("glob", "grep", "ls", "read")
ARTIFACTS = ("patch.diff", "trace.jsonl", "requests.jsonl", "test.log", "daemon.log")


class EvalError(RuntimeError):
    pass


class DeadlineExceeded(EvalError):
    pass


class StepFailed(EvalError):
    """Ocean did something else than the script of the case says."""


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def save_json(path, data):
    """Publish a checkpoint before any subsequent side effect."""
    temporary = path.with_suffix(".tmp")
    with temporary.open("w", encoding="utf-8") as output:
        json.dump(data, output, indent=2)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    temporary.replace(path)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def clean_env(home):
    return {
        "PATH": os.defpath,
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_DATA_HOME": str(home / "data"),
        "XDG_CACHE_HOME": str(home / "cache"),
        "TMPDIR": str(home),
        "LC_ALL": "C",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_ALLOW_PROTOCOL": "file",
        "GIT_TERMINAL_PROMPT": "0",
        "NO_PROXY": "127.0.0.1,localhost",
    }


def git(cwd, *args, **options):
    return subprocess.run(
        ["git", "--no-replace-objects", "-c", "core.hooksPath=/dev/null", "-C", cwd, *args],
        env=clean_env(cwd),
        check=True,
        timeout=60,
        **options,
    )


def validate_suite(suite):
    if not re.fullmatch(r"[0-9a-f]{40}", suite["revision"]):
        raise EvalError("suite requires a full SHA-1 commit")
    if not suite["cases"]:
        raise EvalError("suite must contain at least one case")
    seen = set()
    for case in suite["cases"]:
        name = case["id"]
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", name) or name in seen:
            raise EvalError(f"invalid or duplicate case ID: {name!r}")
        seen.add(name)
        if not case["prompt"].strip():
            raise EvalError(f"{name}: a prompt is required")
        command = case["test"]
        if not isinstance(command, list) or not command or not all(
            isinstance(arg, str) and "\x00" not in arg for arg in command
        ):
            raise EvalError(f"{name}: test must be a nonempty argv array")
        write = case.get("write")
        if write is not None:
            if set(write) != {"path", "content"} or not isinstance(write["content"], str):
                raise EvalError(f"{name}: write requires path and content")
            parts = write["path"].split("/")
            if any(part.lower() in {"", ".", "..", ".git"} for part in parts):
                raise EvalError(f"{name}: write path must be relative to the fixture")
        call = case.get("call")
        if sum(case.get(key) is not None for key in ("write", "call", "steps")) > 1:
            raise EvalError(f"{name}: a case has a write, a call or steps")
        if case.get("steps") is not None:
            validate_steps(name, case)
        if call is not None:
            if set(call) != {"name", "arguments"} or not isinstance(call["arguments"], dict):
                raise EvalError(f"{name}: call requires name and arguments")
            if call["name"] not in READ_ONLY_TOOLS:
                raise EvalError(f"{name}: call requires one of {', '.join(READ_ONLY_TOOLS)}")


# What a step can do -> the fields that may stand beside it.
STEPS = {
    "reply": {"expect", "keep"},
    "event": {"keep"},
    "turn": {"expect", "keep"},
    "http": {"body", "expect", "keep"},
    "restart": set(),
}


def validate_steps(name, case):
    """Refuse a script that would fail for what is written in it, not for what Ocean does."""
    for route in (model_of(case), *logins_of(case)):
        if re.split("[/#]", route)[0] not in stand_in.ADDRESSES:
            raise EvalError(f"{name}: the stand-in cannot serve {route!r}")
    if not all(key.startswith("OCEAN_") and isinstance(value, str) for key, value in case.get("env", {}).items()):
        raise EvalError(f"{name}: env maps names that begin with OCEAN_ to text")
    for path in case.get("files", {}):
        relative_task_path(path, f"{name} file")
    if not isinstance(case["steps"], list) or not case["steps"]:
        raise EvalError(f"{name}: steps must be a nonempty list")
    for number, step in enumerate(case["steps"], 1):
        kinds = [kind for kind in STEPS if kind in step]
        if len(kinds) != 1 or set(step) - STEPS[kinds[0]] - set(kinds):
            raise EvalError(f"{name}: step {number} needs one of {', '.join(STEPS)} and only its fields")
        [kind] = kinds
        if kind == "restart" and step[kind] not in ("kill", "stop"):
            raise EvalError(f"{name}: step {number} restarts with kill or stop")
        if kind == "http" and not re.fullmatch(r"(GET|POST|PUT|PATCH|DELETE) /\S*", step[kind]):
            raise EvalError(f"{name}: step {number} needs a method and a path")
        if kind == "reply" and not stand_in.can_say(step[kind]):
            raise EvalError(f"{name}: step {number} has a reply that no provider gives")


def model_of(case):
    return case.get("model") or MODELS["scripted"][0]


def logins_of(case):
    """The logins that Ocean has: `<provider>`, or `<provider>#<label>` for one more of it."""
    return case.get("logins") or [model_of(case).split("/")[0]]


TASK_ID = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
MIN_TASKS = 20
MAX_STEP_BUDGET = 50
CHECK_FIELDS = {
    "file_text": ({"path"}, {"equals", "contains"}),
    "file_exists": ({"path"}, set()),
    "page_text": (set(), {"contains"}),
    "page_url": (set(), {"equals", "contains"}),
}


def relative_task_path(value, label):
    if not isinstance(value, str) or not value or "\x00" in value or "\\" in value:
        raise EvalError(f"{label}: path must be a nonempty relative string")
    if any(part.lower() in {"", ".", "..", ".git"} for part in value.split("/")):
        raise EvalError(f"{label}: path must be relative and must not traverse")


def validate_task_check(name, check):
    if not isinstance(check, dict) or check.get("type") not in CHECK_FIELDS:
        raise EvalError(f"{name}: check requires a known type")
    required, one_of = CHECK_FIELDS[check["type"]]
    extra = set(check) - {"type"} - required - one_of
    if extra or not required <= set(check):
        raise EvalError(f"{name}: check has missing or unexpected fields")
    if one_of and len(one_of & set(check)) != 1:
        raise EvalError(f"{name}: check requires exactly one of {sorted(one_of)}")
    for key in (one_of | required) & set(check):
        if not isinstance(check[key], str):
            raise EvalError(f"{name}: check {key} must be a string")
    if "path" in check:
        relative_task_path(check["path"], f"{name} check")
    if check["type"] != "file_text" and "contains" in check and not check["contains"]:
        raise EvalError(f"{name}: check contains must not be empty")


def validate_task_start(name, start, root):
    if not isinstance(start, dict) or not start or set(start) - {"page", "files"}:
        raise EvalError(f"{name}: start requires page and/or files")
    if "page" in start:
        relative_task_path(start["page"], f"{name} start page")
        if not (Path(root) / start["page"]).is_file():
            raise EvalError(f"{name}: fixture page not found: {start['page']}")
    if "files" in start:
        files = start["files"]
        if not isinstance(files, dict) or not all(isinstance(text, str) for text in files.values()):
            raise EvalError(f"{name}: start files must map paths to text")
        for path in files:
            relative_task_path(path, f"{name} start file")


def validate_computer_use_tasks(doc, root=None):
    root = Path(root) if root is not None else FIXTURES / "computer-use"
    tasks = doc.get("tasks") if isinstance(doc, dict) else None
    if not isinstance(tasks, list) or len(tasks) < MIN_TASKS:
        raise EvalError(f"task set requires at least {MIN_TASKS} tasks")
    seen = set()
    for task in tasks:
        if not isinstance(task, dict):
            raise EvalError("each task must be an object")
        name = task.get("id")
        if not isinstance(name, str) or not TASK_ID.fullmatch(name) or name in seen:
            raise EvalError(f"invalid or duplicate task ID: {name!r}")
        seen.add(name)
        if set(task) != {"id", "start", "goal", "step_budget", "check"}:
            raise EvalError(f"{name}: task requires exactly id, start, goal, step_budget, check")
        if not isinstance(task["goal"], str) or not task["goal"].strip():
            raise EvalError(f"{name}: a goal is required")
        budget = task["step_budget"]
        if type(budget) is not int or not 1 <= budget <= MAX_STEP_BUDGET:
            raise EvalError(f"{name}: step_budget must be an integer from 1 to {MAX_STEP_BUDGET}")
        validate_task_start(name, task["start"], root)
        validate_task_check(name, task["check"])


FAILURE_CLASSES = (
    "wrong_click",
    "target_not_visible",
    "stalled",
    "model_error",
    "step_budget_hit",
    "check_failed",
    "none",
)
STALL_REPEATS = 3
NOT_VISIBLE_ERROR = re.compile(
    r"not found|no such element|missing element|unresolved|cannot resolve|could not resolve"
    r"|unknown element|not visible|no element|empty perception|perception map is empty",
    re.IGNORECASE,
)
WRONG_CLICK_ERROR = re.compile(
    r"no state change|state did not change|unchanged|expected state|wrong element|wrong click",
    re.IGNORECASE,
)


def classify(outcome):
    """Return the failure class of one computer-use run (pure; no I/O)."""
    if outcome.get("check_passed"):
        return "none"
    if outcome.get("model_error"):
        return "model_error"
    if outcome.get("timed_out") or outcome.get("repeated_action_count", 0) >= STALL_REPEATS:
        return "stalled"
    if outcome.get("steps", 0) >= outcome.get("step_budget", float("inf")):
        return "step_budget_hit"
    error = outcome.get("last_tool_error") or ""
    if NOT_VISIBLE_ERROR.search(error):
        return "target_not_visible"
    if WRONG_CLICK_ERROR.search(error):
        return "wrong_click"
    return "check_failed"


def summarize(results, search_engine=None):
    """Aggregate per-task results: dicts with id, passed, steps, seconds, failure_class.

    grep_calls and shell_searches are optional per result (0 when absent); search_engine is the
    engine the run used, if it chose one."""
    total = len(results)
    passed = sum(1 for result in results if result["passed"])
    counts = dict.fromkeys(FAILURE_CLASSES, 0)
    for result in results:
        counts[result["failure_class"]] += 1
    grep_calls = sum(result.get("grep_calls", 0) for result in results)
    shell_searches = sum(result.get("shell_searches", 0) for result in results)
    return {
        "success_rate": round(passed / total, 4) if total else 0.0,
        "avg_steps": round(sum(result["steps"] for result in results) / total, 2) if total else 0.0,
        "total": total,
        "passed": passed,
        "failure_counts": counts,
        "search_engine": search_engine,
        "grep_calls": grep_calls,
        "shell_searches": shell_searches,
        "avg_grep_calls": round(grep_calls / total, 2) if total else 0.0,
        "avg_shell_searches": round(shell_searches / total, 2) if total else 0.0,
    }


def render_table(summary, results):
    """Plain-text table: one row per task, then the summary and one count per class."""
    rows = [("id", "result", "steps", "grep_calls", "shell_searches", "seconds", "class")]
    for result in results:
        rows.append((
            str(result["id"]),
            "pass" if result["passed"] else "fail",
            str(result["steps"]),
            str(result.get("grep_calls", 0)),
            str(result.get("shell_searches", 0)),
            f"{result['seconds']:.1f}",
            result["failure_class"],
        ))
    widths = [max(len(row[i]) for row in rows) for i in range(len(rows[0]))]
    lines = ["  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip() for row in rows]
    lines.append(
        f"passed {summary['passed']}/{summary['total']}"
        f"  success_rate {summary['success_rate'] * 100:.1f}%"
        f"  avg_steps {summary['avg_steps']:.2f}"
    )
    lines.append(
        f"search_engine {summary.get('search_engine') or 'default'}"
        f"  grep_calls {summary['grep_calls']} (avg {summary['avg_grep_calls']:.2f})"
        f"  shell_searches {summary['shell_searches']} (avg {summary['avg_shell_searches']:.2f})"
    )
    lines.extend(f"{name}: {summary['failure_counts'][name]}" for name in FAILURE_CLASSES)
    return "\n".join(lines) + "\n"


def check_task(check, workdir, page_state):
    """Evaluate one task check against files under workdir and the final page state."""
    kind = check.get("type")
    if kind in {"file_exists", "file_text"}:
        relative_task_path(check.get("path"), "check")
        root = Path(workdir).resolve()
        target = (root / check["path"]).resolve()
        if root != target and root not in target.parents:
            raise EvalError("check: path escapes the working directory")
        if kind == "file_exists":
            return target.is_file()
        try:
            actual = target.read_text()
        except (OSError, UnicodeDecodeError):
            return False
    elif kind == "page_text":
        actual = (page_state or {}).get("text") or ""
    elif kind == "page_url":
        actual = (page_state or {}).get("url") or ""
    else:
        raise EvalError(f"check: unknown type {kind!r}")
    if "equals" in check:
        return actual == check["equals"]
    return check["contains"] in actual


class Agent:
    """Abstract computer-use agent: one observation in, one action dict out."""

    def step(self, observation):
        raise NotImplementedError


class StubAgent(Agent):
    """Replays a scripted action list per task ID; an exception entry is raised."""

    def __init__(self, scripts):
        self.scripts = {name: list(actions) for name, actions in scripts.items()}
        self.cursor = {}

    def step(self, observation):
        name = observation["task_id"]
        index = self.cursor.get(name, 0)
        self.cursor[name] = index + 1
        actions = self.scripts.get(name, [])
        if index >= len(actions):
            return {"tool": "done"}
        action = actions[index]
        if isinstance(action, BaseException) or (isinstance(action, type) and issubclass(action, BaseException)):
            raise action
        return dict(action)


class StubEnvironment:
    """In-memory fake file surface and browser for the stub path (no daemon, browser or network).

    `elements` maps a click target to the page state it produces: {"url": ..., "text": ...}.
    Clicking an unknown target is a tool error; a click that changes nothing is a tool error too.
    """

    def __init__(self, task, elements=None):
        start = task["start"]
        self.task_id = task["id"]
        self.goal = task["goal"]
        self.files = dict(start.get("files", {}))
        self.page = {"url": start.get("page", ""), "text": ""}
        self.elements = dict(elements or {})

    def observe(self, step, last_error):
        return {
            "task_id": self.task_id, "goal": self.goal, "step": step, "last_error": last_error,
            "url": self.page["url"], "text": self.page["text"], "files": sorted(self.files),
        }

    def apply(self, action):
        """Run one action; return a tool error string or None."""
        tool = action.get("tool") if isinstance(action, dict) else None
        try:
            if tool == "click":
                effect = self.elements.get(action.get("target"))
                if effect is None:
                    return f"element not found: {action.get('target')!r}"
                updated = {**self.page, **effect}
                if updated == self.page:
                    return "no state change after click"
                self.page = updated
            elif tool == "write_file":
                relative_task_path(action.get("path"), "write_file")
                if not isinstance(action.get("text"), str):
                    return "write_file: text must be a string"
                self.files[action["path"]] = action["text"]
            elif tool == "move_file":
                relative_task_path(action.get("path"), "move_file")
                relative_task_path(action.get("to"), "move_file")
                if action["path"] not in self.files:
                    return f"file not found: {action['path']}"
                self.files[action["to"]] = self.files.pop(action["path"])
            else:
                return f"unknown tool: {tool!r}"
        except EvalError as error:
            return str(error)
        return None

    def materialize(self, workdir):
        root = Path(workdir)
        for path, text in self.files.items():
            target = root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text)


def run_task(task, agent, environment=None, seconds=60, workdir=None):
    """Drive agent through one task in a stub environment; return the outcome dict for classify."""
    environment = environment or StubEnvironment(task)
    outcome = {
        "id": task["id"], "check_passed": False, "steps": 0, "step_budget": task["step_budget"],
        "timed_out": False, "model_error": None, "repeated_action_count": 0,
        "last_tool_error": None, "seconds": 0.0, "grep_calls": 0, "shell_searches": 0,
    }
    started = time.monotonic()
    with contextlib.ExitStack() as stack:
        if workdir is None:
            workdir = stack.enter_context(tempfile.TemporaryDirectory())
        previous = None
        try:
            with deadline(seconds):
                while outcome["steps"] < outcome["step_budget"]:
                    try:
                        action = agent.step(environment.observe(outcome["steps"], outcome["last_tool_error"]))
                    except DeadlineExceeded:
                        raise
                    except Exception as error:
                        outcome["model_error"] = type(error).__name__
                        break
                    outcome["steps"] += 1
                    if not isinstance(action, dict) or action.get("tool") == "done":
                        break
                    outcome["repeated_action_count"] = outcome["repeated_action_count"] + 1 if action == previous else 1
                    previous = action
                    error = environment.apply(action)
                    if error:
                        outcome["last_tool_error"] = error
                    environment.materialize(workdir)
                    if check_task(task["check"], workdir, environment.page):
                        outcome["check_passed"] = True
                        break
                    if outcome["repeated_action_count"] >= STALL_REPEATS:
                        break
        except DeadlineExceeded:
            outcome["timed_out"] = True
    outcome["seconds"] = round(time.monotonic() - started, 3)
    return outcome


def validate_candidate(suite, endpoint, model, profile, timeout, cost, search_engine):
    if model not in MODELS.get(endpoint, ()):
        raise EvalError(f"{model!r} is unavailable on the selected offline endpoint")
    if endpoint == "scripted" and not all(
        case.get("write") or case.get("call") or case.get("steps") for case in suite["cases"]
    ):
        raise EvalError("scripted endpoint requires a write, a call or steps in every case")
    if endpoint == "fake" and any(case.get("steps") for case in suite["cases"]):
        raise EvalError("steps need the scripted endpoint")
    if profile not in PROFILES or type(timeout) is not int or not 1 <= timeout <= 3600:
        raise EvalError("invalid candidate profile or timeout")
    if cost != 0:
        raise EvalError("offline evaluations require a zero USD budget")
    if search_engine not in (None, *SEARCH_ENGINES):
        raise EvalError(f"unknown search engine: {search_engine!r}")


def snapshot_repo(run, source, revision):
    repo = run / "repo.git"
    repo.mkdir()
    git(repo, "init", "--quiet", "--bare", "--object-format=sha1", "--template=")
    if source:
        git(repo, "fetch", "--quiet", "--no-tags", "--no-recurse-submodules", source, revision)
    else:
        with (FIXTURES / "smoke.fast-import").open("rb") as seed:
            git(repo, "fast-import", "--quiet", stdin=seed)
    resolved = git(repo, "rev-parse", "--verify", f"{revision}^{{commit}}",
                   capture_output=True).stdout.decode().strip()
    if resolved != revision:
        raise EvalError("fixture pin must identify a commit")
    git(repo, "update-ref", "refs/heads/eval-base", revision)


def binary_digest(binary):
    with binary.open("rb") as contents:
        return hashlib.file_digest(contents, "sha256").hexdigest()


def read_suite(path):
    """The suite in a file, or that of a folder, which has one case in each file and
    runs in the bundled repository."""
    if not path.is_dir():
        return read_json(path)
    return {
        "revision": read_json(FIXTURES / "smoke.json")["revision"],
        "cases": [{"id": file.stem, **read_json(file)} for file in sorted(path.glob("*.json"))],
    }


def initialize(args, run):
    suite = read_suite(args.suite or FIXTURES / "smoke.json")
    if args.only:
        if unknown := sorted(set(args.only) - {case["id"] for case in suite["cases"]}):
            raise EvalError(f"unknown case ID: {', '.join(unknown)}")
        suite["cases"] = [case for case in suite["cases"] if case["id"] in args.only]
    validate_suite(suite)
    model = args.model or MODELS[args.endpoint][0]
    validate_candidate(
        suite, args.endpoint, model, args.profile, args.timeout, args.max_cost_usd,
        args.search_engine,
    )
    binary = args.daemon.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise EvalError("daemon must be an executable file")
    # Run roots must be neutral. Git also sees bare repos via --git-dir.
    probe = subprocess.run(
        ["git", "-C", run.parent, "rev-parse", "--git-dir"],
        env=clean_env(run.parent), capture_output=True, timeout=10,
    )
    if probe.returncode == 0:
        raise EvalError("place the run directory outside Git repositories")
    source = args.repo.resolve(strict=True) if args.repo else None
    if (args.suite is None or args.suite.is_dir()) != (source is None):
        raise EvalError("a suite in a file needs --repo, and no other suite takes it")
    run.mkdir(mode=0o700)
    snapshot_repo(run, source, suite["revision"])
    (run / ".lock").touch(mode=0o600, exist_ok=False)
    save_json(run / "run.json", {
        "schema": 1, "suite": suite, "daemon": str(binary),
        "daemon_sha256": binary_digest(binary), "endpoint": args.endpoint,
        "model": model, "profile": args.profile, "timeout_seconds": args.timeout,
        "max_cost_usd": 0, "search_engine": args.search_engine,
    })


def guard(argv):
    """Reap the owned process group when the runner closes its lifetime pipe."""
    try:
        child = subprocess.Popen(argv, stdin=subprocess.DEVNULL, start_new_session=True)
    except OSError as error:
        print(error, file=sys.stderr)
        return 127 if isinstance(error, FileNotFoundError) else 126
    with child:
        signal.signal(signal.SIGTERM, lambda *_: child.terminate())
        try:
            while child.poll() is None:
                if select.select([sys.stdin], [], [], 0.1)[0]:
                    break
        finally:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGKILL)
        status = child.wait()
        return status if status >= 0 else 128 - status


@contextlib.contextmanager
def guarded_process(argv, cwd, env, log, lock):
    with subprocess.Popen(
        [sys.executable, "-IB", __file__, "_guard", *argv],
        cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=log, stderr=log,
        start_new_session=True, pass_fds=(lock.fileno(),),
    ) as child:
        try:
            yield child
        finally:
            child.stdin.close()
            child.wait()


@contextlib.contextmanager
def deadline(seconds):
    def expire(_signum, _frame):
        raise DeadlineExceeded(f"case exceeded {seconds} seconds")

    previous = signal.signal(signal.SIGALRM, expire)
    signal.setitimer(signal.ITIMER_REAL, seconds)
    try:
        yield
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


@contextlib.contextmanager
def daemon_connection(port, member, timeout=10):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        identity = request(connection, "GET", "/v1/identity")
        if identity.get("member_id") != member:
            raise EvalError("loopback listener is not the disposable candidate daemon")
        if connection.sock is None:
            raise EvalError("candidate closed the verified connection")
        yield connection
    finally:
        connection.close()


def exchange(connection, method, path, data=None):
    body = None if data is None else json.dumps(data)
    connection.request(method, path, body, {"Content-Type": "application/json"})
    with connection.getresponse() as response:
        answer = response.read()
        try:
            return response.status, json.loads(answer)
        except ValueError:
            return response.status, {"ok": False, "error": answer.decode(errors="replace")}


def request(connection, method, path, data=None):
    status, payload = exchange(connection, method, path, data)
    if not 200 <= status < 300 or payload.get("ok") is False:
        raise EvalError(f"daemon rejected {method} {path}: {payload}")
    return payload


def mutate(port, member, path, data):
    with daemon_connection(port, member) as connection:
        return request(connection, "POST", path, data)


def free_port():
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        return reservation.getsockname()[1]


def daemon_env(home, member, port):
    """What keeps a disposable daemon in `home` and on its own port."""
    profile = home / "ocean"
    return {
        "OCEAN_UNSUPERVISED": "1", "OCEAN_BIND": f"127.0.0.1:{port}", "OCEAN_MEMBER_ID": member,
        "OCEAN_CONFIG_DIR": str(profile), "OCEAN_DB_PATH": str(profile / "rooms.db"),
        "OCEAN_AUTH_FILE": str(profile / "auth.json"),
        "OCEAN_CODEX_AUTH_FILE": str(profile / "codex-auth.json"),
        "CLAUDE_CONFIG_DIR": str(home / "claude"),
    }


def wait_for_daemon(child, port, member):
    while child.poll() is None:
        try:
            # It listens before it answers. The case's deadline limits the wait.
            with daemon_connection(port, member, timeout=None) as connection:
                health = request(connection, "GET", "/health")
            if health.get("service") != "ocean-daemon":
                raise EvalError("candidate did not identify as ocean-daemon")
            return health.get("rev")
        except ConnectionRefusedError:
            time.sleep(0.05)
    raise EvalError("candidate daemon exited during startup; see daemon.log")


def read_trace(response, trace, session, turn):
    # Ocean emits single-line JSON SSE data. Read through the scoped terminator.
    for line in response:
        if not line.startswith(b"data:"):
            continue
        event = json.loads(line[5:])
        if event.get("session_id") != session or event.get("turn_id") != turn:
            continue
        trace.write(json.dumps(event) + "\n")
        trace.flush()
        if event["type"] == "turn_finished":
            return event
    raise EvalError("agent event stream ended without a terminal event")


def collect_trace(port, member, folder, session, turn):
    with (
        daemon_connection(port, member, timeout=None) as connection,
        (folder / "trace.jsonl").open("w") as trace,
    ):
        connection.request("GET", f"/v1/agent/events?session_id={session}&replay=1")
        with connection.getresponse() as response:
            if response.status != 200:
                raise EvalError(f"agent event stream returned {response.status}")
            return read_trace(response, trace, session, turn)


def validate_write(worktree, write):
    target = worktree / write["path"]
    if target.resolve() != target or (target.exists() and not target.is_file()):
        raise EvalError("scripted write target must be a regular file within the fixture")


PROMPT = {"turn": {}}


def steps_of(case):
    """The whole script of a case: from its prompt, which goes out first unless a `turn`
    comes before the first `reply`, to the end of its last turn."""
    steps = case.get("steps", [])
    if write := case.get("write"):
        steps = [
            {"reply": {"calls": [{"name": "write", "arguments": write}]}},
            {"http": "GET /v1/permissions",
             "expect": {"permissions.0.tool": "write", "permissions.0.args": write},
             "keep": {"permission": "permissions.0.permission_id"}},
            {"http": "POST /v1/permissions/$permission/decision",
             "body": {"permission_id": "$permission", "decision": "allow", "decision_token": "$token"}},
            {"reply": "Done."},
        ]
    elif call := case.get("call"):
        steps = [{"reply": {"calls": [call]}}, {"reply": "Done."}]
    first = next((step for step in steps if "turn" in step or "reply" in step), {})
    steps = list(steps) if "turn" in first else [PROMPT, *steps]
    if {"reply", "turn"} & set(steps[-1]):
        steps.append({"event": {"type": "turn_finished", "status": "completed"}})
    return steps


def login_block(login):
    """What `auth.json` holds for a login. A Codex login is a ChatGPT plan, the others are keys."""
    key = stand_in.secret(login)
    if login.startswith("openai-codex"):
        return {"type": "oauth", "access": key, "refresh": key, "expires": 4102444800000, "accountId": key}
    return {"api_key": key}


class Script:
    """Plays the steps of one case, one after the other, against a daemon of its own."""

    def __init__(self, config, case, worktree, folder, lock):
        self.config, self.case, self.folder, self.lock = config, case, folder, lock
        self.profile = case.get("profile") or config["profile"]
        self.home = folder / "home"
        self.home.mkdir(mode=0o700)
        # What `$name` stands for in a step.
        self.names = {"cwd": str(worktree), "token": secrets.token_hex(32), "fixtures": str(FIXTURES)}
        # Requests and events of the daemon come in here, from threads.
        self.inbox = queue.SimpleQueue()
        self.requests, self.events, self.starts = [], [], {}
        self.daemon, self.finished, self.seen = contextlib.ExitStack(), None, "nothing"

    def furnish(self, model):
        """Write the daemon's folder. `model` is the stand-in, or None for a fake model of the daemon."""
        settings = self.fill(self.case.get("settings", ""))
        if "[titles]" not in settings:
            # A title is one more request, at no certain time.
            settings += "\n[titles]\nautomatic = false\n"
        files = {"ocean.toml": settings, **self.case.get("files", {})}
        self.env = {
            "OCEAN_MODEL": self.case.get("model") or self.config["model"], "OCEAN_YOLO": "0",
            "OCEAN_PROVIDER_FALLBACK": "", **self.case.get("env", {}),
            # Nothing outside this machine answers.
            "HTTPS_PROXY": "http://127.0.0.1:9", "HTTP_PROXY": "http://127.0.0.1:9",
        }
        if self.config.get("search_engine"):
            self.env["OCEAN_SEARCH_ENGINE"] = self.config["search_engine"]
        if model:
            for provider, name in stand_in.ADDRESSES.items():
                self.env[name] = f"{model.address}/{provider}"
            for issuer in ("ANTHROPIC", "CHATGPT", "OPENAI"):
                self.env[f"OCEAN_OAUTH_{issuer}_TOKEN_URL"] = f"{model.address}/token"
            files["auth.json"] = json.dumps({login: login_block(login) for login in logins_of(self.case)})
        (self.home / "ocean").mkdir(mode=0o700)
        for name, text in files.items():
            path = self.home / "ocean" / name
            path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            path.touch(mode=0o600)
            path.write_text(text)

    def play(self):
        with contextlib.ExitStack() as stack:
            model = None
            if self.config["endpoint"] == "scripted":
                model = stack.enter_context(stand_in.StandIn(logins_of(self.case), self.inbox.put))
            self.furnish(model)
            stack.callback(lambda: self.daemon.close())
            revision = self.start()
            stack.callback(self.stop_jobs)
            created = self.ask("POST", "/v1/agent/sessions", {
                "workspace_root": self.names["cwd"], "client_type": self.profile,
            })
            if created["cwd"] != self.names["cwd"] or created["client_type"] != self.profile:
                raise EvalError("daemon session did not bind the fixture workspace and profile")
            self.names["session"] = created["session_id"]
            self.listen()
            steps = steps_of(self.case)
            # Numbered as they are written.
            for number, step in enumerate(steps, 0 if steps[0] is PROMPT else 1):
                where = f"step {number} ({next(kind for kind in STEPS if kind in step)})"
                self.seen = "nothing"
                try:
                    self.take(step)
                except DeadlineExceeded as error:
                    raise DeadlineExceeded(f"{error}, {where} saw {self.seen}") from None
                except StepFailed as error:
                    raise StepFailed(f"{where}: {error}") from None
            if self.waiting():
                raise StepFailed("the model was asked again after the last step")
        return {"daemon_revision": revision, "terminal_event": self.finished}

    def start(self):
        self.member, self.port = "qa01-" + secrets.token_hex(16), free_port()
        env = {**clean_env(self.home), **self.env, **daemon_env(self.home, self.member, self.port)}
        self.daemon = contextlib.ExitStack()
        log = self.daemon.enter_context((self.folder / "daemon.log").open("ab"))
        self.process = self.daemon.enter_context(
            guarded_process([self.config["daemon"]], self.home, env, log, self.lock))
        return wait_for_daemon(self.process, self.port, self.member)

    def restart(self, how):
        if how == "stop":
            self.process.terminate()
            self.process.wait()
        self.daemon.close()
        self.events.clear()
        self.start()
        self.listen()

    def stop_jobs(self):
        """Commands in the background outlive their daemon."""
        try:
            for job in self.ask("GET", "/v1/jobs")["jobs"]:
                if job["state"] == "running":
                    self.ask("POST", f"/v1/jobs/{job['job']}/stop")
        except DeadlineExceeded:
            raise
        except (EvalError, OSError, ValueError, http.client.HTTPException) as error:
            print(f"ocean-eval: a command may still run: {error}", file=sys.stderr)

    def listen(self):
        """Read the events of the session until its daemon ends."""
        process, port, member = self.process, self.port, self.member
        path = f"/v1/agent/events?session_id={self.names['session']}&replay=1"

        def read():
            with contextlib.suppress(EvalError, OSError, ValueError, http.client.HTTPException):
                with daemon_connection(port, member, timeout=None) as connection:
                    connection.request("GET", path)
                    with connection.getresponse() as response:
                        for line in response:
                            if line.startswith(b"data:"):
                                self.inbox.put((process, json.loads(line[5:])))
            self.inbox.put((process, None))

        threading.Thread(target=read, daemon=True).start()

    def hear(self, wait=True):
        """Sort what came in, after waiting for something new."""
        while wait or not self.inbox.empty():
            wait = False
            one = self.inbox.get()
            if isinstance(one, stand_in.Request):
                one.view = stand_in.view(one, self.starts)
                self.requests.append(one)
                self.note("requests.jsonl", {
                    **{key: one.view[key] for key in ("provider", "login", "bytes", "start")}, "body": one.body,
                })
                continue
            process, event = one
            if process is not self.process:
                continue
            if event is None:
                raise EvalError("the event stream of the daemon ended; see daemon.log")
            self.events.append(event)
            if event.get("type") == "turn_finished":
                self.finished = event
            self.note("trace.jsonl", event)

    def note(self, name, line):
        with (self.folder / name).open("a") as file:
            file.write(json.dumps(line) + "\n")

    def waiting(self):
        self.hear(wait=False)
        self.requests = [request for request in self.requests if not request.gone()]
        return self.requests

    def fill(self, value):
        """`value` with each `$name` that the script knows replaced."""
        if isinstance(value, dict):
            return {key: self.fill(one) for key, one in value.items()}
        if isinstance(value, list):
            return [self.fill(one) for one in value]
        if not isinstance(value, str):
            return value
        return re.sub(r"\$(\w+)", lambda name: str(self.names.get(name[1], name[0])), value)

    def keep(self, data, wanted):
        """Give names to values of `data`: `{name: path}`, or `{name: [path, pattern]}` for a part."""
        for name, place in wanted.items():
            path, pattern = place if isinstance(place, list) else (place, None)
            value = stand_in.look_up(data, path)
            found = re.search(pattern, str(value)) if pattern else value is not None
            if not found:
                raise StepFailed(f"nothing to keep as {name}: {path} is {stand_in.shown(value)}")
            self.names[name] = found[1 if found.re.groups else 0] if pattern else value

    def take(self, step):
        written, step = step, self.fill(step)
        if "restart" in step:
            return self.restart(step["restart"])
        if "turn" in step:
            step = {
                **step, "http": "POST /v1/agent/turns", "keep": {"turn": "turn_id", **step.get("keep", {})},
                "body": {
                    "session_id": self.names["session"], "cwd": self.names["cwd"],
                    "client_type": self.profile, "decision_token": self.names["token"],
                    "prompt": self.case["prompt"], "advisor": {"enabled": False}, **step["turn"],
                },
            }
        if "http" in step:
            data = self.call(step)
        elif "event" in step:
            data = self.event(step["event"])
        else:
            request = self.asked()
            data = request.view
            if wrong := stand_in.mismatch(data, step.get("expect", {})):
                raise StepFailed(wrong)
        self.keep(data, step.get("keep", {}))
        if "reply" in step:
            reply = self.fill(written["reply"])
            request.reply.put({"text": reply} if isinstance(reply, str) else reply)

    def ask(self, method, path, data=None):
        with daemon_connection(self.port, self.member) as connection:
            return request(connection, method, path, data)

    def call(self, step):
        """Send a request to the daemon. A GET is repeated until its answer is as expected."""
        method, path = step["http"].split(" ")
        if "expect" not in step:
            return self.ask(method, path, step.get("body"))
        while True:
            with daemon_connection(self.port, self.member) as connection:
                status, payload = exchange(connection, method, path, step.get("body"))
            data = {**payload, "http": status}
            wrong = stand_in.mismatch(data, step["expect"])
            if not wrong:
                return data
            if method != "GET":
                raise StepFailed(wrong)
            self.seen = wrong
            time.sleep(0.05)

    def event(self, wanted):
        """The next event of the session that is as `wanted`."""
        while True:
            while not self.events:
                unanswered = self.waiting()
                if self.events:
                    break
                # Only a cancelled turn ends while its model is silent.
                if unanswered and wanted.get("status") in ("completed", "failed"):
                    raise StepFailed("the model was asked once more, and no step answers it")
                self.hear()
            event = self.events.pop(0)
            wrong = stand_in.mismatch(event, wanted)
            if wrong and event.get("type") == "turn_finished":
                raise StepFailed(f"{wrong}, and the turn ended: {json.dumps(event)}")
            if not wrong:
                return event
            self.seen = f"no such event; the last was {json.dumps(event)[:300]}"

    def asked(self):
        """The next request of the daemon to its model."""
        while not self.waiting():
            for event in self.events:
                if event.get("type") == "turn_finished":
                    raise StepFailed(f"the model was not asked, and the turn ended: {json.dumps(event)}")
            self.hear()
        return self.requests.pop(0)


def execute_turn(config, case, worktree, folder, lock):
    return Script(config, case, worktree, folder, lock).play()


def save_patch(folder, worktree, revision):
    git(worktree, "add", "-A")
    with (folder / "patch.diff").open("wb") as patch:
        git(worktree, "diff", "--cached", "--binary", "--no-ext-diff", revision, stdout=patch)


def evaluate_case(run, config, case, lock):
    folder = run / case["id"]
    folder.mkdir(mode=0o700, exist_ok=True)
    repo = run / "repo.git"
    worktree = folder / "worktree"
    revision = config["suite"]["revision"]
    state_file = folder / "state.json"
    state = read_json(state_file) if state_file.exists() else {}
    stage = state.get("stage")

    if stage in {"turn_started", "test_started"}:
        return {"status": "interrupted", "score": None, "error": f"interrupted at {stage}"}
    with deadline(config["timeout_seconds"]):
        if stage is None:
            # A worktree left by interrupted preparation has never run a turn.
            if worktree.exists():
                git(repo, "worktree", "remove", "--force", worktree)
            git(repo, "worktree", "add", "--quiet", "--detach", worktree, revision)
            if config["endpoint"] == "scripted" and case.get("write"):
                validate_write(worktree, case["write"])
            if binary_digest(Path(config["daemon"])) != config["daemon_sha256"]:
                raise EvalError("candidate binary changed since run creation")
            save_json(state_file, {"stage": "turn_started"})
            state = execute_turn(config, case, worktree, folder, lock)
            state["stage"] = "turn_finished"
            save_json(state_file, state)
        evidence = {k: v for k, v in state.items() if k != "stage"}
        save_patch(folder, worktree, revision)
        save_json(state_file, {**state, "stage": "test_started"})
        with (folder / "test.log").open("wb") as log:
            with guarded_process(case["test"], worktree, clean_env(folder), log, lock) as child:
                status = child.wait()
        if status >= 126:
            return {**evidence, "status": "error", "score": None, "test_exit_code": status}
        return {
            **evidence, "status": "passed" if status == 0 else "failed",
            "score": int(status == 0), "test_exit_code": status,
        }


def run_cases(run, lock):
    config = read_json(run / "run.json")
    if config["schema"] != 1:
        raise EvalError("unsupported run schema")
    suite = config["suite"]
    validate_suite(suite)
    validate_candidate(
        suite, config["endpoint"], config["model"], config["profile"],
        config["timeout_seconds"], config["max_cost_usd"], config.get("search_engine"),
    )
    results = []
    for case in suite["cases"]:
        folder = run / case["id"]
        result_file = folder / "result.json"
        if result_file.exists():
            result = read_json(result_file)
        else:
            try:
                result = evaluate_case(run, config, case, lock)
            except (DeadlineExceeded, TimeoutError) as error:
                result = {"status": "timeout", "score": None, "error": str(error)}
            except StepFailed as error:
                result = {"status": "failed", "score": 0, "error": str(error)}
            except (
                EvalError, OSError, ValueError, KeyError, TypeError,
                http.client.HTTPException, subprocess.SubprocessError,
            ) as error:
                result = {"status": "error", "score": None, "error": str(error)}
            result.update(
                id=case["id"], cost_usd=0,
                artifacts={name: f"{case['id']}/{name}" for name in ARTIFACTS
                           if (folder / name).is_file()},
            )
            save_json(result_file, result)
        worktree = folder / "worktree"
        if worktree.exists():
            git(run / "repo.git", "worktree", "remove", "--force", worktree)
        results.append(result)
        summary = {
            "schema": 1, "revision": config["suite"]["revision"],
            "candidate": {key: config.get(key) for key in (
                "daemon_sha256", "endpoint", "model", "profile", "search_engine",
            )},
            "timeout_seconds": config["timeout_seconds"], "max_cost_usd": 0,
            "cost_usd": 0, "cases": results,
        }
        save_json(run / "results.json", summary)
    print(json.dumps(summary, indent=2))
    if any(result["score"] is None for result in results):
        return 2
    return int(any(result["score"] == 0 for result in results))


COMPUTER_USE_TASKS = FIXTURES / "computer-use" / "tasks.json"
DEFAULT_LOCAL_ENDPOINT = "http://127.0.0.1:1234/v1"
READBACK_PROMPT = (
    "Call browser_eval_js exactly once with the expression "
    "JSON.stringify({url: location.href, text: document.body.innerText}) "
    "and then reply Done. Take no other action."
)


def _stub_write(path, text):
    return {"tool": "write_file", "path": path, "text": text}


# Scripted solutions for the stub: they exercise the driver, scoring and table in CI.
# Tasks without a script end immediately and score as check_failed.
STUB_SCRIPTS = {
    "browse-open-about": [{"tool": "click", "target": "About"}],
    "browse-click-button": [{"tool": "click", "target": "Press"}],
    "file-create-hello": [_stub_write("hello.txt", "Hello, Ocean")],
    "file-create-nested": [_stub_write("notes/todo.txt", "buy milk\n")],
    "file-edit-replace-word": [_stub_write("draft.txt", "The slow brown fox\n")],
    "file-append-line": [_stub_write("log.txt", "start\ndone\n")],
    "file-rename": [{"tool": "move_file", "path": "old-name.txt", "to": "new-name.txt"}],
    "file-move-into-dir": [{"tool": "move_file", "path": "a.txt", "to": "archive/a.txt"}],
    "file-copy-content": [_stub_write("dst.txt", "copy me\n")],
    "file-edit-json-version": [_stub_write("config.json", '{\n  "name": "demo",\n  "version": 2\n}\n')],
    "file-rename-and-edit": [
        {"tool": "move_file", "path": "draft.md", "to": "final.md"},
        _stub_write("final.md", "# Final\nBody text\n"),
    ],
    "file-move-and-rename": [
        {"tool": "move_file", "path": "inbox/report.txt", "to": "archive/2024-report.txt"},
    ],
}
STUB_ELEMENTS = {
    "browse-open-about": {"About": {"url": "pages/about.html"}},
    "browse-click-button": {"Press": {"text": "Button clicked"}},
}


def result_row(outcome):
    failure = classify(outcome)
    return {
        "id": outcome["id"], "passed": failure == "none", "steps": outcome["steps"],
        "seconds": outcome["seconds"], "failure_class": failure,
        "grep_calls": outcome.get("grep_calls", 0), "shell_searches": outcome.get("shell_searches", 0),
    }


def parse_trace(path):
    """Reduce one daemon turn trace to step count, repeat count, searches, last tool error and tool outputs."""
    started, finished = {}, []
    searches = {"grep_calls": 0, "shell_searches": 0}
    calls, repeats, run, previous = 0, 0, 0, None
    for line in Path(path).read_text().splitlines():
        event = json.loads(line)
        if event.get("type") == "tool_call_started":
            call = event["call"]
            started[call["id"]] = call
            calls += 1
            search_count.count_call(call.get("name"), call.get("args_json"), searches)
            key = (call["name"], json.dumps(call.get("args_json"), sort_keys=True))
            run = run + 1 if key == previous else 1
            previous = key
            repeats = max(repeats, run)
        elif event.get("type") == "tool_call_finished":
            finished.append((started.get(event["call_id"], {}).get("name"), event["result"]))
    failures = [result.get("output") for _name, result in finished if not result.get("ok")]
    return {
        "steps": calls, "repeated_action_count": repeats, **searches,
        "last_tool_error": str(failures[-1])[:200] if failures else None,
        "finished": finished,
    }


def parse_page_state(finished):
    """Read the url/text object the readback turn's browser_eval_js call returned."""
    for name, result in reversed(finished):
        if name != "browser_eval_js" or not result.get("ok"):
            continue
        output = str(result.get("output", ""))
        for match in re.finditer(r"\{.*\}", output, re.DOTALL):
            with contextlib.suppress(ValueError):
                state = json.loads(match.group(0))
                if isinstance(state, dict) and "url" in state:
                    return {"url": str(state["url"]), "text": str(state.get("text", ""))}
    return None


def approve_all(port, member, session, token, stop):
    """Allow every permission the session raises; the daemon is disposable and workspace-scoped."""
    while not stop.is_set():
        try:
            with daemon_connection(port, member) as connection:
                pending = request(connection, "GET", "/v1/permissions")["permissions"]
            for permission in pending:
                if permission.get("session_id") == session:
                    pid = permission["permission_id"]
                    mutate(port, member, f"/v1/permissions/{pid}/decision", {
                        "permission_id": pid, "decision": "allow", "decision_token": token,
                    })
        except (EvalError, OSError, ValueError, KeyError):
            pass
        stop.wait(0.1)


def daemon_turn(port, member, config, session, workdir, prompt, folder):
    folder.mkdir(mode=0o700, exist_ok=True)
    token = secrets.token_hex(32)
    # Kept in the turn folder, so posting the same turn again repeats its id and starts nothing twice.
    id_file = folder / "message_id"
    message_id = id_file.read_text().strip() if id_file.is_file() else ""
    try:
        uuid.UUID(message_id)
    except ValueError:
        # The daemon parses the id as a UUID; an empty or older "eval-..." id is replaced.
        message_id = str(uuid.uuid4())
        id_file.write_text(message_id)
    ack = mutate(port, member, "/v1/agent/turns", {
        "session_id": session, "cwd": str(workdir), "prompt": prompt,
        "client_type": "cli", "model_id": config["model"],
        "decision_token": token, "advisor": {"enabled": False},
        "message_id": message_id,
    })
    if ack["session_id"] != session:
        raise EvalError("daemon turn acknowledgement changed sessions")
    stop = threading.Event()
    approver = threading.Thread(target=approve_all, args=(port, member, session, token, stop), daemon=True)
    approver.start()
    try:
        finished = collect_trace(port, member, folder, session, ack["turn_id"])
    finally:
        stop.set()
        approver.join()
    return finished, parse_trace(folder / "trace.jsonl")


def run_daemon_task(config, task, folder, lock):
    """Drive one task through a disposable Ocean daemon session and score it from page and file state."""
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    workdir = folder / "work"
    workdir.mkdir(mode=0o700, exist_ok=True)
    for path, text in task["start"].get("files", {}).items():
        target = workdir / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
    prompt = task["goal"] + f"\nYour working directory is {workdir}."
    if task["start"].get("page"):
        prompt += (
            " Use the browser tools (browser_navigate, browser_click, browser_type, browser_read_page) "
            f"and start at {(config['root'] / task['start']['page']).as_uri()}."
        )
    outcome = {
        "id": task["id"], "check_passed": False, "steps": 0, "step_budget": task["step_budget"],
        "timed_out": False, "model_error": None, "repeated_action_count": 0,
        "last_tool_error": None, "seconds": 0.0,
    }
    started = time.monotonic()
    member = "cu-" + secrets.token_hex(16)
    home = folder / "home"
    home.mkdir(mode=0o700, exist_ok=True)
    (home / "ocean").mkdir(mode=0o700, exist_ok=True)
    port = free_port()
    env = {
        **clean_env(home), **daemon_env(home, member, port), "OCEAN_YOLO": "0",
        "OCEAN_MODEL": config["model"], "OCEAN_OPENAI_BASE_URL": config["endpoint"],
        "OCEAN_OPENAI_API_KEY": "local-model",
        **({"OCEAN_SEARCH_ENGINE": config["search_engine"]} if config.get("search_engine") else {}),
    }
    page_state = None
    try:
        with deadline(config["timeout"]), (folder / "daemon.log").open("wb") as log:
            with guarded_process([config["daemon"]], home, env, log, lock) as child:
                wait_for_daemon(child, port, member)
                created = mutate(port, member, "/v1/agent/sessions", {
                    "workspace_root": str(workdir), "client_type": "cli",
                })
                session = created["session_id"]
                finished, trace = daemon_turn(port, member, config, session, workdir, prompt, folder / "turn")
                outcome.update({key: trace[key] for key in (
                    "steps", "repeated_action_count", "last_tool_error", "grep_calls", "shell_searches",
                )})
                if finished.get("status") != "completed":
                    outcome["model_error"] = "turn_" + str(finished.get("status"))
                if task["check"]["type"].startswith("page_"):
                    _done, readback = daemon_turn(
                        port, member, config, session, workdir, READBACK_PROMPT, folder / "readback",
                    )
                    page_state = parse_page_state(readback["finished"])
    except DeadlineExceeded:
        outcome["timed_out"] = True
    except (EvalError, OSError, ValueError, KeyError, TypeError) as error:
        outcome["model_error"] = type(error).__name__
    outcome["check_passed"] = check_task(task["check"], workdir, page_state)
    outcome["seconds"] = round(time.monotonic() - started, 3)
    return outcome


def computer_use(args):
    tasks_path = Path(args.tasks).resolve(strict=True)
    doc = read_json(tasks_path)
    root = tasks_path.parent
    validate_computer_use_tasks(doc, root)
    if args.agent == "daemon":
        if args.daemon is None:
            raise EvalError("--agent daemon requires --daemon PATH to an ocean-daemon binary")
        if not args.model:
            raise EvalError("--agent daemon requires --model (the model name served at --endpoint)")
        if not re.fullmatch(r"https?://[^\s?#@]+", args.endpoint):
            raise EvalError("--endpoint must be an http(s) URL without credentials or a query")
        binary = args.daemon.resolve(strict=True)
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise EvalError("daemon must be an executable file")
    tasks = doc["tasks"]
    if args.only:
        unknown = sorted(set(args.only) - {task["id"] for task in tasks})
        if unknown:
            raise EvalError(f"unknown task ID: {', '.join(unknown)}")
        tasks = [task for task in tasks if task["id"] in args.only]
    out = args.out.resolve() if args.out else None
    if out is not None:
        out.mkdir(mode=0o700, parents=True, exist_ok=True)
        (out / "tasks").mkdir(exist_ok=True)
    results = []
    with contextlib.ExitStack() as stack:
        scratch = out or Path(stack.enter_context(tempfile.TemporaryDirectory()))
        if args.agent == "daemon":
            lock = stack.enter_context((scratch / ".lock").open("a+b"))
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            model = args.model if args.model.startswith("openai-compatible/") else "openai-compatible/" + args.model
            config = {
                "daemon": str(binary), "model": model, "endpoint": args.endpoint,
                "timeout": args.timeout, "root": root, "search_engine": args.search_engine,
            }
        for task in tasks:
            if args.agent == "stub":
                environment = StubEnvironment(task, STUB_ELEMENTS.get(task["id"]))
                outcome = run_task(task, StubAgent(STUB_SCRIPTS), environment, seconds=args.timeout)
            else:
                outcome = run_daemon_task(config, task, scratch / "daemon" / task["id"], lock)
            results.append(result_row(outcome))
            if out is not None:
                save_json(out / "tasks" / f"{task['id']}.json", {**results[-1], "outcome": outcome})
    summary = summarize(results, args.search_engine if args.agent == "daemon" else None)
    table = render_table(summary, results)
    sys.stdout.write(table)
    if out is not None:
        (out / "table.txt").write_text(table)
        save_json(out / "summary.json", {"agent": args.agent, **summary})
    return 0


def take_score(args):
    result = score.measure(__file__, args.daemon)
    save_json(args.file.resolve(), result)
    print(score.in_words(result))
    for name, case in result["cases"].items():
        if case["status"] != "passed":
            print(f"- {name} {case['status']}: {case['error']}")
    return 0


def compare_scores(args):
    old, new = score.read_score(args.old), score.read_score(args.new)
    worse, unknown = score.compare(old, new, score.read_accepted())
    print(f"Before {score.in_words(old)}\nNow {score.in_words(new)}")
    if "recordings" in old:
        print(f"\n{score.in_a_table(old, new)}\n")
    for line in worse + unknown:
        print(f"- {line}")
    code, verdict = (1, "Worse.") if worse else (2, "No verdict.") if unknown else (0, "Not worse.")
    print(verdict)
    return code


def timeout_value(value):
    seconds = int(value)
    if not 1 <= seconds <= 3600:
        raise argparse.ArgumentTypeError("timeout must be 1–3600 seconds")
    return seconds


def cost_value(value):
    try:
        return Decimal(value)
    except InvalidOperation as error:
        raise argparse.ArgumentTypeError("expected a USD amount") from error


def main(argv):
    if argv[:1] == ["_guard"]:
        return guard(argv[1:])
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    start = modes.add_parser("run", help="create and evaluate a new run")
    start.add_argument("directory", type=Path)
    start.add_argument("--daemon", type=Path, required=True)
    start.add_argument("--suite", type=Path)
    start.add_argument("--repo", type=Path)
    start.add_argument("--only", nargs="+", metavar="ID", help="leave the other cases out")
    start.add_argument("--endpoint", choices=MODELS, default="scripted")
    start.add_argument("--model")
    start.add_argument("--profile", choices=PROFILES, default="cli")
    start.add_argument("--timeout", type=timeout_value, default=30, metavar="SECONDS")
    start.add_argument("--max-cost-usd", type=cost_value, default=0)
    start.add_argument("--search-engine", choices=SEARCH_ENGINES,
                       help="what searches for grep; without it, the daemon's own choice")
    resume = modes.add_parser("resume", help="continue a checkpointed run")
    resume.add_argument("directory", type=Path)
    cu = modes.add_parser("computer-use", help="score an agent on the frozen computer-use task set")
    cu.add_argument("--tasks", type=Path, default=COMPUTER_USE_TASKS)
    cu.add_argument("--agent", choices=("stub", "daemon"), default="stub")
    cu.add_argument("--daemon", type=Path)
    cu.add_argument("--endpoint", default=DEFAULT_LOCAL_ENDPOINT)
    cu.add_argument("--search-engine", choices=SEARCH_ENGINES,
                    help="what searches for grep with --agent daemon; without it, the daemon's own choice")
    cu.add_argument("--model")
    cu.add_argument("--timeout", type=timeout_value, default=120, metavar="SECONDS")
    cu.add_argument("--only", nargs="+", metavar="ID")
    cu.add_argument("--out", type=Path)
    take = modes.add_parser("score", help="play the old faults against a daemon and write what came out")
    take.add_argument("file", type=Path)
    take.add_argument("--daemon", type=Path, required=True)
    two = modes.add_parser("compare", help="fail when a score is worse than an older one")
    two.add_argument("old", type=Path)
    two.add_argument("new", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.mode == "computer-use":
            return computer_use(args)
        if args.mode == "score":
            return take_score(args)
        if args.mode == "compare":
            return compare_scores(args)
        run = args.directory.resolve()
        if args.mode == "run":
            initialize(args, run)
        if run.stat().st_uid != os.getuid() or run.stat().st_mode & 0o077:
            raise EvalError("run directory must be private and owned by the current user")
        with (run / ".lock").open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return run_cases(run, lock)
    except KeyboardInterrupt:
        return 130
    except (EvalError, OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError) as error:
        print(f"ocean-eval: {error}", file=sys.stderr)
        return 2


def interrupt(_signum, _frame):
    raise KeyboardInterrupt


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupt)
    sys.exit(main(sys.argv[1:]))
