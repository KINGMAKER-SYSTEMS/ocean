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


FIXTURES = Path(__file__).resolve().with_name("eval-fixtures")
MODELS = {
    "scripted": ("openai-compatible/qa01-scripted",),
    "fake": ("fake-ok",),
}
PROFILES = ("cli", "tui", "acp-zed", "surface-web")
SEARCH_ENGINES = ("classic", "native")
# The daemon runs these without asking for permission.
READ_ONLY_TOOLS = ("glob", "grep", "ls", "read")
ARTIFACTS = ("patch.diff", "trace.jsonl", "tools.jsonl", "test.log", "daemon.log")


class EvalError(RuntimeError):
    pass


class DeadlineExceeded(EvalError):
    pass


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
        if call is not None:
            if write is not None:
                raise EvalError(f"{name}: a case has either a write or a call")
            if set(call) != {"name", "arguments"} or not isinstance(call["arguments"], dict):
                raise EvalError(f"{name}: call requires name and arguments")
            if call["name"] not in READ_ONLY_TOOLS:
                raise EvalError(f"{name}: call requires one of {', '.join(READ_ONLY_TOOLS)}")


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


def summarize(results):
    """Aggregate per-task results: dicts with id, passed, steps, seconds, failure_class."""
    total = len(results)
    passed = sum(1 for result in results if result["passed"])
    counts = dict.fromkeys(FAILURE_CLASSES, 0)
    for result in results:
        counts[result["failure_class"]] += 1
    return {
        "success_rate": round(passed / total, 4) if total else 0.0,
        "avg_steps": round(sum(result["steps"] for result in results) / total, 2) if total else 0.0,
        "total": total,
        "passed": passed,
        "failure_counts": counts,
    }


def render_table(summary, results):
    """Plain-text table: one row per task, then the summary and one count per class."""
    rows = [("id", "result", "steps", "seconds", "class")]
    for result in results:
        rows.append((
            str(result["id"]),
            "pass" if result["passed"] else "fail",
            str(result["steps"]),
            f"{result['seconds']:.1f}",
            result["failure_class"],
        ))
    widths = [max(len(row[i]) for row in rows) for i in range(5)]
    lines = ["  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip() for row in rows]
    lines.append(
        f"passed {summary['passed']}/{summary['total']}"
        f"  success_rate {summary['success_rate'] * 100:.1f}%"
        f"  avg_steps {summary['avg_steps']:.2f}"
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
        "last_tool_error": None, "seconds": 0.0,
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
        case.get("write") or case.get("call") for case in suite["cases"]
    ):
        raise EvalError("scripted endpoint requires a write or a call in every case")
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


def initialize(args, run):
    suite = read_json(args.suite or FIXTURES / "smoke.json")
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
    if (args.suite is None) != (source is None):
        raise EvalError("supply --suite and --repo together")
    run.mkdir(mode=0o700)
    snapshot_repo(run, source, suite["revision"])
    (run / ".lock").touch(mode=0o600, exist_ok=False)
    save_json(run / "run.json", {
        "schema": 1, "suite": suite, "daemon": str(binary),
        "daemon_sha256": binary_digest(binary), "endpoint": args.endpoint,
        "model": model, "profile": args.profile, "timeout_seconds": args.timeout,
        "max_cost_usd": 0, "search_engine": args.search_engine,
    })


def scripted_reply(model, messages, call):
    if messages and messages[-1]["role"] == "tool":
        delta = {"content": "Done."}
        reason = "stop"
    else:
        delta = {"tool_calls": [{
            "index": 0, "id": f"call_qa01_{call['name']}", "type": "function",
            "function": {"name": call["name"], "arguments": json.dumps(call["arguments"])},
        }]}
        reason = "tool_calls"
    chunk = {"model": model, "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
    return f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode()


@contextlib.contextmanager
def provider_endpoint(config, case, folder):
    if config["endpoint"] == "fake":
        yield {}
        return

    model = config["model"].split("/", 1)[1]
    call = case.get("call") or {"name": "write", "arguments": case["write"]}

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            try:
                length = int(self.headers.get("Content-Length", 0))
                if self.path != "/v1/chat/completions" or not 0 < length <= 1_048_576:
                    raise ValueError("unsupported request")
                request = json.loads(self.rfile.read(length))
                if request["model"] != model or request["stream"] is not True:
                    raise ValueError("unsupported model or response mode")
                body = scripted_reply(model, request["messages"], call)
                with (folder / "tools.jsonl").open("a", encoding="utf-8") as tools:
                    tools.write(json.dumps(request.get("tools")) + "\n")
            except (ValueError, KeyError, TypeError):
                self.send_error(400)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield {
                "OCEAN_OPENAI_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
                "OCEAN_OPENAI_API_KEY": "offline-fixture",
            }
        finally:
            server.shutdown()
            thread.join()


def guard(argv):
    """Reap the owned process group when the runner closes its lifetime pipe."""
    try:
        child = subprocess.Popen(argv, stdin=subprocess.DEVNULL, start_new_session=True)
    except OSError as error:
        print(error, file=sys.stderr)
        return 127 if isinstance(error, FileNotFoundError) else 126
    with child:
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
def daemon_connection(port, member, timeout=2):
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


def request(connection, method, path, data=None):
    body = None if data is None else json.dumps(data)
    connection.request(method, path, body, {"Content-Type": "application/json"})
    with connection.getresponse() as response:
        payload = json.load(response)
        if not 200 <= response.status < 300 or payload.get("ok") is False:
            raise EvalError(f"daemon rejected {method} {path}: {payload}")
        return payload


def mutate(port, member, path, data):
    with daemon_connection(port, member) as connection:
        return request(connection, "POST", path, data)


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


def approve_fixture_write(port, member, session, turn, write, token):
    while True:
        with daemon_connection(port, member) as connection:
            pending = request(connection, "GET", "/v1/permissions")["permissions"]
            for permission in pending:
                if permission.get("session_id") != session or permission["request_id"] != turn:
                    continue
                if permission["tool"] != "write" or permission["args"] != write:
                    raise EvalError("candidate requested an unexpected permission")
                pid = permission["permission_id"]
                mutate(port, member, f"/v1/permissions/{pid}/decision", {
                    "permission_id": pid, "decision": "allow", "decision_token": token,
                })
                return True
        with daemon_connection(port, member) as connection:
            requests = request(connection, "GET", "/v1/requests")["requests"]
        if any(r["request_id"] == turn and r["state"] in {"completed", "errored", "cancelled"}
               for r in requests):
            return False
        time.sleep(0.05)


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


def execute_turn(config, case, worktree, folder, lock):
    member = "qa01-" + secrets.token_hex(16)
    home = folder / "home"
    home.mkdir(mode=0o700)
    profile = home / "ocean"
    profile.mkdir(mode=0o700)
    env = clean_env(home)
    env.update(
        OCEAN_UNSUPERVISED="1", OCEAN_YOLO="0", OCEAN_MODEL=config["model"],
        OCEAN_CONFIG_DIR=str(profile), OCEAN_DB_PATH=str(profile / "rooms.db"),
        OCEAN_AUTH_FILE=str(profile / "auth.json"),
        OCEAN_CODEX_AUTH_FILE=str(profile / "codex-auth.json"),
        CLAUDE_CONFIG_DIR=str(home / "claude"), OCEAN_MEMBER_ID=member,
    )
    if config.get("search_engine"):
        env["OCEAN_SEARCH_ENGINE"] = config["search_engine"]
    write = case.get("write") if config["endpoint"] == "scripted" else None
    with (
        provider_endpoint(config, case, folder) as provider,
        (folder / "daemon.log").open("wb") as log,
    ):
        env.update(provider)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        env["OCEAN_BIND"] = f"127.0.0.1:{port}"
        with guarded_process([config["daemon"]], home, env, log, lock) as child:
            revision = wait_for_daemon(child, port, member)
            created = mutate(port, member, "/v1/agent/sessions", {
                "workspace_root": str(worktree), "client_type": config["profile"],
            })
            if created["cwd"] != str(worktree) or created["client_type"] != config["profile"]:
                raise EvalError("daemon session did not bind the fixture workspace and profile")
            session = created["session_id"]
            token = secrets.token_hex(32)
            ack = mutate(port, member, "/v1/agent/turns", {
                "session_id": session, "cwd": str(worktree), "prompt": case["prompt"],
                "client_type": config["profile"], "model_id": config["model"],
                "decision_token": token, "advisor": {"enabled": False},
            })
            if ack["session_id"] != session:
                raise EvalError("daemon turn acknowledgement changed sessions")
            turn = ack["turn_id"]
            approved = write and approve_fixture_write(port, member, session, turn, write, token)
            finished = collect_trace(port, member, folder, session, turn)
            if finished["status"] == "completed" and write and not approved:
                raise EvalError("scripted write completed without fixture approval")
            return {"daemon_revision": revision, "terminal_event": finished}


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
        if state["terminal_event"]["status"] != "completed":
            return {**evidence, "status": "error", "score": None, "error": "daemon turn failed"}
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
            except DeadlineExceeded as error:
                result = {"status": "timeout", "score": None, "error": str(error)}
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
    }


def parse_trace(path):
    """Reduce one daemon turn trace to step count, repeat count, last tool error and tool outputs."""
    started, finished = {}, []
    calls, repeats, run, previous = 0, 0, 0, None
    for line in Path(path).read_text().splitlines():
        event = json.loads(line)
        if event.get("type") == "tool_call_started":
            call = event["call"]
            started[call["id"]] = call
            calls += 1
            key = (call["name"], json.dumps(call.get("args_json"), sort_keys=True))
            run = run + 1 if key == previous else 1
            previous = key
            repeats = max(repeats, run)
        elif event.get("type") == "tool_call_finished":
            finished.append((started.get(event["call_id"], {}).get("name"), event["result"]))
    failures = [result.get("output") for _name, result in finished if not result.get("ok")]
    return {
        "steps": calls, "repeated_action_count": repeats,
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
    ack = mutate(port, member, "/v1/agent/turns", {
        "session_id": session, "cwd": str(workdir), "prompt": prompt,
        "client_type": "cli", "model_id": config["model"],
        "decision_token": token, "advisor": {"enabled": False},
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
    profile = home / "ocean"
    profile.mkdir(mode=0o700, exist_ok=True)
    env = clean_env(home)
    env.update(
        OCEAN_UNSUPERVISED="1", OCEAN_YOLO="0", OCEAN_MODEL=config["model"],
        OCEAN_CONFIG_DIR=str(profile), OCEAN_DB_PATH=str(profile / "rooms.db"),
        OCEAN_AUTH_FILE=str(profile / "auth.json"),
        OCEAN_CODEX_AUTH_FILE=str(profile / "codex-auth.json"),
        CLAUDE_CONFIG_DIR=str(home / "claude"), OCEAN_MEMBER_ID=member,
        OCEAN_OPENAI_BASE_URL=config["endpoint"], OCEAN_OPENAI_API_KEY="local-model",
    )
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    env["OCEAN_BIND"] = f"127.0.0.1:{port}"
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
                outcome.update({key: trace[key] for key in ("steps", "repeated_action_count", "last_tool_error")})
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
                "timeout": args.timeout, "root": root,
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
    summary = summarize(results)
    table = render_table(summary, results)
    sys.stdout.write(table)
    if out is not None:
        (out / "table.txt").write_text(table)
        save_json(out / "summary.json", {"agent": args.agent, **summary})
    return 0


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
    cu.add_argument("--model")
    cu.add_argument("--timeout", type=timeout_value, default=120, metavar="SECONDS")
    cu.add_argument("--only", nargs="+", metavar="ID")
    cu.add_argument("--out", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.mode == "computer-use":
            return computer_use(args)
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
