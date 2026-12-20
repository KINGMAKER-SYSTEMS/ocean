"""Tests for the ocean-desktop-control plugin against a fake pilot socket.

Standard library only; runs on /usr/bin/python3 (3.9). Nothing here touches
the real pilot socket, the Ocean daemon, or the desktop.
"""

import importlib.util
import io
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
ENTRY = ROOT / "ocean-desktop-control.py"
SPEC = importlib.util.spec_from_file_location("ocean_desktop_control", ENTRY)
module = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(module)

FORBIDDEN_METHODS = {"decide", "resume", "shutdown", "configure"}


def short_tempdir():
    """Unix socket paths are limited to ~104 bytes on macOS."""
    path = tempfile.mkdtemp(prefix="odc-")
    if len(path) > 70:
        shutil.rmtree(path)
        path = tempfile.mkdtemp(prefix="odc-", dir="/tmp")
    return path


# --------------------------------------------------------------------------
# Minimal TOML reader for the subset plugin.toml uses (key = value, [[tool]],
# basic strings, integers, floats, booleans, arrays, inline tables). Used when
# tomllib (3.11+) is not available, and cross-checked against it when it is.


class MiniToml:
    def __init__(self, text):
        self.text = text
        self.i = 0

    def parse(self):
        root = {}
        current = root
        for line in self.text.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            if stripped.startswith("[["):
                name = stripped[2:stripped.index("]]")].strip()
                current = {}
                root.setdefault(name, []).append(current)
                continue
            if stripped.startswith("["):
                raise ValueError("tables are not used by plugin.toml: " + stripped)
            key, _, rest = stripped.partition("=")
            key = key.strip()
            if not re.fullmatch(r"[A-Za-z0-9_-]+", key):
                raise ValueError("unsupported key: " + key)
            self.text_line, self.i = rest, 0
            value = self.value()
            self.ws()
            if self.i < len(self.text_line) and not self.text_line[self.i:].lstrip().startswith("#"):
                raise ValueError("trailing text after value: " + rest)
            if key in current:
                raise ValueError("duplicate key: " + key)
            current[key] = value
        return root

    def ws(self):
        while self.i < len(self.text_line) and self.text_line[self.i] in " \t":
            self.i += 1

    def value(self):
        self.ws()
        s, i = self.text_line, self.i
        c = s[i]
        if c == '"':
            j = i + 1
            while s[j] != '"':
                j += 2 if s[j] == "\\" else 1
            self.i = j + 1
            return json.loads(s[i:j + 1])
        if c == "[":
            self.i += 1
            items = []
            while True:
                self.ws()
                if s[self.i] == "]":
                    self.i += 1
                    return items
                items.append(self.value())
                self.ws()
                if s[self.i] == ",":
                    self.i += 1
        if c == "{":
            self.i += 1
            table = {}
            while True:
                self.ws()
                if s[self.i] == "}":
                    self.i += 1
                    return table
                m = re.match(r"[A-Za-z0-9_-]+", s[self.i:])
                key = m.group(0)
                self.i += len(key)
                self.ws()
                assert s[self.i] == "=", s[self.i:]
                self.i += 1
                table[key] = self.value()
                self.ws()
                if s[self.i] == ",":
                    self.i += 1
        m = re.match(r"true|false|[-+]?\d+(\.\d+)?", s[i:])
        if not m:
            raise ValueError("unsupported value: " + s[i:])
        self.i += len(m.group(0))
        token = m.group(0)
        if token in ("true", "false"):
            return token == "true"
        return float(token) if "." in token else int(token)


def load_manifest():
    text = (ROOT / "plugin.toml").read_text()
    parsed = MiniToml(text).parse()
    try:
        import tomllib  # type: ignore
    except ImportError:
        return parsed
    official = tomllib.loads(text)
    assert official == parsed, "MiniToml disagrees with tomllib"
    return official


# --------------------------------------------------------------------------
# Fake pilot


class FakePilot:
    """A scripted stand-in for the pilot control socket in PILOT.md.

    `on_say` is called with (pilot, params) and may schedule events with
    `pilot.later(delay, event)`; `continue` calls it too. Every connected client
    receives every event. `legacy = True` answers with the older, looser shapes
    (no task_id from `say`, no review/last_error in `status`, bare lists) to
    exercise the plugin's fallbacks.
    """

    def __init__(self, path):
        self.path = path
        self.lock = threading.Lock()
        self.clients = []
        self.requests = []
        self.state = "idle"
        self.task = None
        self.histories = {}
        self.tasks = []
        self.on_say = None
        self.review = None
        self.last_error = None
        self.stopped_by = None
        self.legacy = False
        self.say_error = None  # e.g. "stopped": refuse the next say like the pilot does
        self.mute = False  # accept connections, never answer
        self.split_writes = False
        self.noise = False
        self.counter = 0
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(path)
        self.server.listen(16)
        self.running = True
        self.thread = threading.Thread(target=self.accept_loop, daemon=True)
        self.thread.start()

    def close(self):
        self.running = False
        try:
            self.server.close()
        except OSError:
            pass
        with self.lock:
            for client in self.clients:
                try:
                    client.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def accept_loop(self):
        while self.running:
            try:
                client, _ = self.server.accept()
            except OSError:
                return
            with self.lock:
                self.clients.append(client)
            threading.Thread(target=self.client_loop, args=(client,), daemon=True).start()

    def write(self, client, obj):
        data = (json.dumps(obj) + "\n").encode()
        try:
            if self.noise:
                client.sendall(b"not json at all\n[1,2]\n" + json.dumps({"event": "mystery", "x": 1}).encode() + b"\n")
            if self.split_writes:
                for k in range(0, len(data), 7):
                    client.sendall(data[k:k + 7])
                    time.sleep(0.001)
            else:
                client.sendall(data)
        except OSError:
            pass

    def broadcast(self, event):
        event = dict(event, ts=time.time())
        if event.get("event") == "state":
            self.state = event["state"]
        if event.get("event") == "review":
            self.review = {k: event.get(k) for k in ("task_id", "title", "detail", "risk", "timeout_ms")}
            self.review["opened"] = event["ts"]
        if event.get("event") == "review_result":
            self.review = None
        if event.get("event") == "error":
            self.last_error = {"message": event.get("message"), "ts": event["ts"]}
        if event.get("task_id"):
            self.histories.setdefault(event["task_id"], []).append(event)
        if event.get("event") == "task_done" and self.task and self.task["id"] == event["task_id"]:
            self.task = None
        with self.lock:
            clients = list(self.clients)
        for client in clients:
            self.write(client, event)

    def later(self, delay, event):
        def fire():
            time.sleep(delay)
            if self.running:
                self.broadcast(event)

        threading.Thread(target=fire, daemon=True).start()

    def client_loop(self, client):
        try:
            self.serve_client(client)
        finally:
            with self.lock:
                if client in self.clients:
                    self.clients.remove(client)
            client.close()

    def serve_client(self, client):
        buffer = b""
        while self.running:
            try:
                chunk = client.recv(4096)
            except OSError:
                return
            if not chunk:
                return
            buffer += chunk
            while b"\n" in buffer:
                raw, buffer = buffer.split(b"\n", 1)
                request = json.loads(raw)
                with self.lock:
                    self.requests.append(request)
                if self.mute:
                    continue
                self.write(client, self.answer(request))

    def methods(self):
        with self.lock:
            return [r["method"] for r in self.requests]

    def answer(self, request):
        method, params, rid = request["method"], request.get("params") or {}, request["id"]
        if method == "status":
            task = dict(self.task) if self.task else None
            if task:
                task["step"] = len([e for e in self.histories.get(task["id"], []) if e["event"] == "step"])
                task["state"] = "running"
            result = {"state": self.state, "task": task, "session_id": "sess-1",
                      "models": {"planner": "p", "vision": "v"},
                      "deskd": {"version": "0.1", "permissions": {"screen": "granted"}}}
            if not self.legacy:
                result.update(review=self.review, last_error=self.last_error)
                if self.state == "stopped":
                    result["stopped_by"] = self.stopped_by or "api"
        elif method in ("say", "continue"):
            if self.state == "stopped" or self.say_error:
                code, self.say_error = self.say_error or "stopped", None
                return {"id": rid, "error": {"code": code, "message": "refused"}}
            if self.review and not self.legacy and (method == "continue" or params.get("source") == "agent"):
                # PILOT.md: agent text while a review is open is refused and changes nothing.
                return {"id": rid, "error": {"code": "review_open", "message": "a review is open; only the person can answer it"}}
            self.counter += 1
            if self.on_say:
                self.on_say(self, params)
            result = {"turn_id": f"turn-{self.counter}"}
            if not self.legacy:
                result["task_id"] = self.task["id"] if self.task else None
            if method == "continue":
                result["parent"] = params.get("task_id")
        elif method == "stop":
            already = self.state == "stopped"
            if not already:
                self.later(0, {"event": "state", "state": "stopped"})
            self.state = "stopped"
            self.stopped_by = "api"
            result = {"state": "stopped", "already": already}
        elif method == "history":
            task_id = params.get("task_id") or (self.task["id"] if self.task else None)
            entries = self.histories.get(task_id, [])[-int(params.get("limit", 200)):]
            result = entries if self.legacy else {"task_id": task_id, "entries": entries}
        elif method == "tasks":
            rows = sorted(self.tasks, key=lambda t: t.get("started") or 0, reverse=True)
            result = rows if self.legacy else {"tasks": rows[:int(params.get("limit", 50))]}
        else:
            return {"id": rid, "error": {"code": "bad_request", "message": f"unexpected {method}"}}
        return {"id": rid, "result": result}


def start_task(pilot, task_id, goal):
    pilot.task = {"id": task_id, "goal": goal}
    pilot.tasks.append({"id": task_id, "goal": goal, "state": "running", "ok": None, "steps": 0,
                        "started": time.time(), "ended": None, "ms": None, "session_id": "sess-1"})


def quick_script(pilot, params, task_id="t1", delay=0.05):
    start_task(pilot, task_id, params["text"])
    pilot.later(delay, {"event": "state", "state": "thinking"})
    pilot.later(delay * 2, {"event": "plan", "task_id": task_id, "steps": [{"text": "open", "state": "todo"}]})
    pilot.later(delay * 3, {"event": "state", "state": "acting"})
    pilot.later(delay * 4, {"event": "step", "task_id": task_id, "n": 1, "action": "click", "target": {"label": "Sort"}, "risk": "low", "ok": True, "ms": {"total": 120}, "via": "ax"})
    pilot.later(delay * 5, {"event": "caption", "task_id": task_id, "text": "Sorted by date", "role": "assistant"})
    pilot.later(delay * 6, {"event": "task_done", "task_id": task_id, "ok": True, "summary": "Sorted the folder by date.", "steps": 1, "ms": 900, "first_action_ms": 300})
    pilot.later(delay * 7, {"event": "state", "state": "idle"})


class PilotTestCase(unittest.TestCase):
    def setUp(self):
        self.dir = short_tempdir()
        self.sock = os.path.join(self.dir, "pilot.sock")
        self.pilot = FakePilot(self.sock)
        self.control = module.DesktopControl(lambda: self.sock)

    def tearDown(self):
        self.pilot.close()
        shutil.rmtree(self.dir, ignore_errors=True)

    def invoke(self, name, args=None):
        return self.control.invoke(name, args or {})

    @staticmethod
    def data(result):
        return json.loads(result.rstrip().splitlines()[-1])


# --------------------------------------------------------------------------


class ManifestTests(unittest.TestCase):
    def test_manifest_matches_live_list_tools(self):
        manifest = load_manifest()
        for field in ("name", "version", "entry"):
            self.assertIsInstance(manifest[field], str)
            self.assertTrue(manifest[field])
        self.assertEqual(manifest["name"], module.PLUGIN_NAME)
        self.assertEqual(manifest["entry"], ENTRY.name)
        self.assertTrue(os.access(ROOT / manifest["entry"], os.X_OK), "entry must be executable")
        declared = [(t["name"], t["description"], t["input_schema"]) for t in manifest["tool"]]
        live = [(t["name"], t["description"], t["inputSchema"]) for t in module.TOOLS]
        self.assertEqual(declared, live)

    def test_tool_names_are_unique_and_namespace_safe(self):
        names = [t["name"] for t in module.TOOLS]
        self.assertEqual(len(names), len(set(names)))
        for name in names:
            self.assertRegex(name, r"^[a-z][a-z0-9_]*$")
            self.assertNotIn("__", name)
        for tool in module.TOOLS:
            self.assertEqual(tool["inputSchema"]["type"], "object")

    def test_read_and_act_are_separate_and_there_is_no_approval_tool(self):
        names = set(module.TOOL_NAMES)
        groups = (module.READ_ONLY_TOOLS, module.ACTING_TOOLS, module.STOP_TOOLS)
        self.assertEqual(set().union(*groups), names)
        self.assertEqual(sum(len(g) for g in groups), len(names), "groups overlap")
        self.assertEqual(module.STOP_TOOLS, {"desktop_stop"})
        text = (ROOT / "plugin.toml").read_text()
        self.assertLess(text.index("# ---- Acting group"), text.index("# ---- Stop group"))
        self.assertLess(text.index("# ---- Stop group"), text.index('name = "desktop_stop"'))
        redirect = next(t["description"] for t in module.TOOLS if t["name"] == "desktop_redirect")
        self.assertIn("would cancel the action the person is looking at", redirect)
        for name in names:
            for word in ("decide", "approve", "allow", "resume", "config", "shutdown"):
                self.assertNotIn(word, name)
        for name in ("desktop_task", "desktop_redirect"):
            description = next(t["description"] for t in module.TOOLS if t["name"] == name)
            self.assertIn("no tool for either", description)

    def test_entry_has_no_forbidden_pilot_methods(self):
        source = ENTRY.read_text()
        for method in FORBIDDEN_METHODS:
            self.assertNotRegex(source, r"\.call\(\s*['\"]%s['\"]" % method)
            self.assertNotRegex(source, r"\.send\(\s*['\"]%s['\"]" % method)


class ReadToolTests(PilotTestCase):
    def test_status_idle(self):
        result = self.invoke("desktop_status")
        self.assertIn("State: idle", result)
        data = self.data(result)
        self.assertEqual(data["pilot"], "running")
        self.assertIsNone(data["review_waiting"])

    def test_status_reports_pending_review_and_points_at_screen(self):
        start_task(self.pilot, "t9", "send the report")
        self.pilot.state = "review"
        self.pilot.review = {"task_id": "t9", "title": "Send email to Sam", "detail": "Subject: Report",
                             "risk": "high", "opened": time.time(), "timeout_ms": 30000}
        self.pilot.last_error = {"message": "grounding failed once", "ts": time.time()}
        result = self.invoke("desktop_status")
        self.assertNotIn("history", self.pilot.methods())  # read from status, not the journal
        self.assertEqual(self.data(result)["last_error"], "grounding failed once")
        self.assertEqual(self.data(result)["review_waiting"]["timeout_ms"], 30000)
        data = self.data(result)
        self.assertEqual(data["review_waiting"]["title"], "Send email to Sam")
        self.assertEqual(data["review_waiting"]["risk"], "high")
        self.assertIn("look at the screen", result)
        self.assertIn("no tool for either", result)

    def test_status_review_from_history_on_an_older_pilot(self):
        self.pilot.legacy = True
        start_task(self.pilot, "t9", "send the report")
        self.pilot.state = "review"
        self.pilot.histories["t9"] = [
            {"event": "review", "task_id": "t9", "title": "Send email to Sam", "detail": "", "risk": "high"},
            {"event": "error", "task_id": "t9", "message": "old error"},
        ]
        data = self.data(self.invoke("desktop_status"))
        self.assertEqual(data["review_waiting"]["title"], "Send email to Sam")
        self.assertEqual(data["last_error"], "old error")

    def test_status_reports_who_stopped(self):
        self.pilot.state = "stopped"
        self.pilot.stopped_by = "hotkey"
        result = self.invoke("desktop_status")
        self.assertEqual(self.data(result)["stopped_by"], "hotkey")
        self.assertIn("(by hotkey)", result)

    def test_tasks_and_history(self):
        now = time.time()
        self.pilot.tasks = [
            {"id": "a", "goal": "old", "state": "failed", "ok": False, "steps": 4, "started": now - 100, "ended": now - 90, "ms": 10000, "session_id": "s"},
            {"id": "b", "parent": "a", "goal": "new", "state": "done", "ok": True, "steps": 2, "started": now - 10, "ended": now - 4, "ms": 6000, "session_id": "s"},
        ]
        result = self.invoke("desktop_tasks", {"limit": 5})
        data = self.data(result)
        self.assertEqual([t["id"] for t in data["tasks"]], ["b", "a"])
        self.assertEqual(data["tasks"][0]["duration_s"], 6.0)
        self.assertEqual((data["tasks"][0]["ok"], data["tasks"][0]["steps"], data["tasks"][0]["parent"]), (True, 2, "a"))
        self.assertIn("not ok, 4 steps", result)
        self.pilot.legacy = True  # bare list, ISO times, no ok/steps/ms
        self.pilot.tasks = [{"id": "c", "goal": "g", "state": "done", "started": "2026-12-19T10:00:00Z", "ended": "2026-12-19T10:00:05Z"}]
        self.assertEqual(self.data(self.invoke("desktop_tasks"))["tasks"][0]["duration_s"], 5.0)
        self.pilot.legacy = False
        self.pilot.histories["b"] = [
            {"event": "step", "task_id": "b", "n": 1, "action": "click", "target": "Save", "risk": "low", "ok": True, "ms": {"total": 80}, "via": "ax"},
            {"event": "model_io", "task_id": "b", "prompt": "SECRET PROMPT"},
            {"event": "task_done", "task_id": "b", "ok": True, "summary": "saved", "steps": 1, "ms": 500},
        ]
        self.pilot.task = {"id": "b", "goal": "new"}
        result = self.invoke("desktop_history")  # default: the current task
        self.assertEqual(self.data(result)["task_id"], "b")
        self.assertIn("click 'Save'", result)
        self.assertNotIn("SECRET PROMPT", result)
        self.assertEqual([e["kind"] for e in self.data(result)["entries"]], ["step", "task_done"])

    def test_history_is_bounded(self):
        self.pilot.histories["big"] = [
            {"event": "step", "task_id": "big", "n": n, "action": "type", "target": "x" * 500, "risk": "low", "ok": True}
            for n in range(1, 400)
        ]
        result = self.invoke("desktop_history", {"task_id": "big", "limit": 50})
        self.assertLessEqual(len(result), module.MAX_RESULT_CHARS)
        json.loads(result.splitlines()[-1])


class ActingToolTests(PilotTestCase):
    def test_task_completes_within_wait(self):
        self.pilot.on_say = quick_script
        result = self.invoke("desktop_task", {"goal": "sort my downloads by date", "wait_s": 5})
        data = self.data(result)
        self.assertEqual(data["status"], "done")
        self.assertEqual(data["task_id"], "t1")
        self.assertTrue(data["result"]["ok"])
        self.assertIn("Sorted the folder by date.", result)
        say = [r for r in self.pilot.requests if r["method"] == "say"][0]
        self.assertEqual(say["params"], {"text": "sort my downloads by date", "source": "agent"})

    def test_task_id_comes_from_say_and_other_tasks_events_are_ignored(self):
        def script(pilot, params):
            quick_script(pilot, params, task_id="mine", delay=0.1)
            pilot.later(0.02, {"event": "step", "task_id": "other", "n": 9, "action": "drag", "risk": "low", "ok": True})
            pilot.later(0.03, {"event": "review", "task_id": "other", "title": "not mine", "detail": "", "risk": "high"})
            pilot.later(0.04, {"event": "task_done", "task_id": "other", "ok": False, "summary": "WRONG TASK", "steps": 9})

        self.pilot.on_say = script
        result = self.invoke("desktop_task", {"goal": "sort", "wait_s": 5})
        data = self.data(result)
        self.assertEqual(data["task_id"], "mine")
        self.assertEqual(data["result"]["summary"], "Sorted the folder by date.")
        self.assertNotIn("WRONG TASK", result)
        self.assertIsNone(data["review_waiting"])

    def test_older_pilot_without_task_id_in_say_reply(self):
        self.pilot.legacy = True
        self.pilot.on_say = quick_script
        data = self.data(self.invoke("desktop_task", {"goal": "sort", "wait_s": 5}))
        self.assertEqual((data["status"], data["task_id"]), ("done", "t1"))

    def test_stop_landing_between_status_and_say_is_reported_plainly(self):
        self.pilot.say_error = "stopped"
        result = self.invoke("desktop_task", {"goal": "x", "wait_s": 1})
        self.assertEqual(self.data(result)["refused"], "stopped")
        self.assertIn("Only the person at the screen", result)

    def test_review_opening_between_status_and_say_is_reported_plainly(self):
        # desktop_task: status said idle, then a review opened before `say` arrived.
        self.pilot.say_error = "review_open"
        result = self.invoke("desktop_task", {"goal": "x", "wait_s": 1})
        data = self.data(result)
        self.assertEqual((data["ok"], data["refused"]), (False, "review_open"))
        self.assertEqual(data["pilot_error"]["code"], "review_open")
        self.assertIn("only the person at the screen can answer it", result)
        self.assertNotIn("Traceback", result)
        # desktop_redirect: status said acting with no review, then one opened.
        start_task(self.pilot, "t6", "sort")
        self.pilot.state = "acting"
        self.pilot.say_error = "review_open"
        result = self.invoke("desktop_redirect", {"text": "sort by name"})
        self.assertEqual(self.data(result)["refused"], "review_open")
        self.assertIn("only the person at the screen can answer it", result)
        self.assertFalse(set(self.pilot.methods()) & FORBIDDEN_METHODS, self.pilot.methods())

    def test_continue_while_review_open_is_refused_by_the_pilot(self):
        # The fake pilot refuses agent text while a review is open, as PILOT.md says.
        start_task(self.pilot, "r3", "post")
        self.pilot.broadcast({"event": "review", "task_id": "r3", "title": "Send", "detail": "", "risk": "high", "timeout_ms": 30000})
        self.pilot.task = None  # the review outlives the plugin's view of a running task
        result = self.invoke("desktop_task", {"goal": "go on", "continue_task_id": "r3", "wait_s": 1})
        data = self.data(result)
        self.assertEqual(data["refused"], "review_open")
        self.assertIsNotNone(self.pilot.review)  # nothing was answered or cancelled
        self.assertFalse(set(self.pilot.methods()) & FORBIDDEN_METHODS, self.pilot.methods())

    def test_task_outlives_wait_then_desktop_wait_picks_it_up(self):
        self.pilot.on_say = lambda p, params: quick_script(p, params, task_id="slow", delay=0.4)
        began = time.monotonic()
        first = self.data(self.invoke("desktop_task", {"goal": "slow job", "wait_s": 1}))
        self.assertLess(time.monotonic() - began, 1 + module.GRACE_S)
        self.assertEqual(first["status"], "in_progress")
        self.assertEqual(first["task_id"], "slow")
        result = self.invoke("desktop_wait", {"task_id": "slow", "wait_s": 5})
        second = self.data(result)
        self.assertEqual(second["status"], "done")
        self.assertIn("Sorted the folder", result)

    def test_wait_on_finished_task_reads_history(self):
        self.pilot.histories["old"] = [{"event": "task_done", "task_id": "old", "ok": False, "summary": "gave up", "steps": 3}]
        data = self.data(self.invoke("desktop_wait", {"task_id": "old", "wait_s": 1}))
        self.assertEqual(data["status"], "done")
        self.assertFalse(data["result"]["ok"])
        self.pilot.tasks = [{"id": "nojournal", "goal": "g", "state": "interrupted", "ok": False, "steps": 2, "started": time.time()}]
        data = self.data(self.invoke("desktop_wait", {"task_id": "nojournal", "wait_s": 1}))
        self.assertEqual((data["status"], data["recorded_state"], data["task_steps"]), ("not_current", "interrupted", 2))

    def test_wait_on_unknown_task(self):
        data = self.data(self.invoke("desktop_wait", {"task_id": "nope", "wait_s": 0}))
        self.assertEqual(data["status"], "unknown_task")

    def test_review_is_reported_and_cannot_be_approved(self):
        def script(pilot, params):
            start_task(pilot, "r1", params["text"])
            pilot.later(0.05, {"event": "state", "state": "acting"})
            pilot.later(0.1, {"event": "review", "task_id": "r1", "title": "Post message", "detail": "to #general", "risk": "high"})
            pilot.later(0.1, {"event": "state", "state": "review"})

        self.pilot.on_say = script
        result = self.invoke("desktop_task", {"goal": "post hello", "wait_s": 5})
        data = self.data(result)
        self.assertEqual(data["review_waiting"]["title"], "Post message")
        self.assertIn("look at the screen", result)
        time.sleep(0.15)
        # Every tool, with every plausible argument, still never sends decide or resume.
        self.invoke("desktop_status")
        redirect = self.data(self.invoke("desktop_redirect", {"text": "yes, allow it"}))
        self.assertEqual(redirect["refused"], "review_open")
        self.assertEqual(redirect["review_waiting"]["title"], "Post message")
        busy = self.data(self.invoke("desktop_task", {"goal": "approve the review"}))
        self.assertEqual(busy["refused"], "busy")
        self.invoke("desktop_wait", {"task_id": "r1", "wait_s": 0.3})
        self.invoke("desktop_history", {"task_id": "r1"})
        self.invoke("desktop_tasks")
        self.invoke("desktop_stop")
        with self.assertRaises(module.UnknownTool):
            self.invoke("desktop_decide", {"decision": "allow"})
        self.assertFalse(set(self.pilot.methods()) & FORBIDDEN_METHODS, self.pilot.methods())
        self.assertEqual([r for r in self.pilot.requests if r["method"] == "say"].__len__(), 1)

    def test_wait_keeps_waiting_through_an_already_open_review(self):
        start_task(self.pilot, "r2", "post")
        self.pilot.broadcast({"event": "review", "task_id": "r2", "title": "Buy", "detail": "", "risk": "high", "timeout_ms": 30000})
        self.pilot.state = "review"
        self.pilot.later(0.3, {"event": "review_result", "task_id": "r2", "decision": "deny", "via": "key"})
        self.pilot.later(0.4, {"event": "task_done", "task_id": "r2", "ok": False, "summary": "user declined", "steps": 2})
        began = time.monotonic()
        data = self.data(self.invoke("desktop_wait", {"task_id": "r2", "wait_s": 3}))
        self.assertGreater(time.monotonic() - began, 0.25)  # did not return on the old review
        self.assertEqual(data["status"], "done")
        self.assertIsNone(data["review_waiting"])

    def test_continue_is_one_call_and_starts_a_new_task(self):
        def script(pilot, params):
            start_task(pilot, "t0b", params["text"])
            pilot.later(0.05, {"event": "task_done", "task_id": "t0b", "ok": True, "summary": "renamed", "steps": 1})

        self.pilot.on_say = script
        data = self.data(self.invoke("desktop_task", {"goal": "now rename it", "continue_task_id": "t0", "wait_s": 3}))
        self.assertEqual((data["task_id"], data["parent"], data["status"]), ("t0b", "t0", "done"))
        self.assertEqual([m for m in self.pilot.methods() if m in ("continue", "say")], ["continue"])
        self.assertEqual(self.pilot.requests[1]["params"], {"task_id": "t0", "text": "now rename it", "source": "agent"})

    def test_redirect_while_acting(self):
        start_task(self.pilot, "t5", "sort")
        self.pilot.state = "acting"
        data = self.data(self.invoke("desktop_redirect", {"text": "sort by name instead"}))
        self.assertTrue(data["ok"])
        self.assertEqual(data["task_id"], "t5")
        self.assertEqual(self.pilot.requests[-1]["params"], {"text": "sort by name instead", "source": "agent"})

    def test_redirect_refused_while_paused(self):
        # Paused is the person's state: an agent's correction must not set it moving.
        start_task(self.pilot, "t7", "sort")
        self.pilot.state = "paused"
        result = self.invoke("desktop_redirect", {"text": "continue"})
        data = self.data(result)
        self.assertEqual((data["ok"], data["refused"], data["task_id"]), (False, "paused", "t7"))
        self.assertNotIn("say", self.pilot.methods())

    def test_person_only_refusals_from_the_pilot_are_reported_plainly(self):
        for code, words in (("paused", "only they can continue it"),
                            ("waiting_for_person", "an agent cannot answer it for them")):
            self.pilot.say_error = code
            result = self.invoke("desktop_task", {"goal": "x", "wait_s": 1})
            data = self.data(result)
            self.assertEqual((data["ok"], data["refused"]), (False, code))
            self.assertEqual(data["pilot_error"]["code"], code)
            self.assertIn(words, result)
            self.assertIn("nothing was changed", result)
        self.assertFalse(set(self.pilot.methods()) & FORBIDDEN_METHODS, self.pilot.methods())

    def test_redirect_refused_when_listening(self):
        self.pilot.state = "listening"  # a resting state: no task to redirect
        self.assertEqual(self.data(self.invoke("desktop_redirect", {"text": "x"}))["refused"], "no_task")

    def test_task_allowed_when_listening(self):
        self.pilot.state = "listening"
        self.pilot.on_say = quick_script
        self.assertEqual(self.data(self.invoke("desktop_task", {"goal": "sort", "wait_s": 5}))["status"], "done")

    def test_redirect_refused_when_idle_or_stopped(self):
        self.assertEqual(self.data(self.invoke("desktop_redirect", {"text": "x"}))["refused"], "no_task")
        self.pilot.state = "stopped"
        self.assertEqual(self.data(self.invoke("desktop_redirect", {"text": "x"}))["refused"], "stopped")
        self.assertNotIn("say", self.pilot.methods())

    def test_task_refused_after_stop(self):
        self.pilot.state = "stopped"
        result = self.invoke("desktop_task", {"goal": "do it anyway"})
        self.assertEqual(self.data(result)["refused"], "stopped")
        self.assertIn("Only the person at the screen", result)
        self.assertNotIn("say", self.pilot.methods())

    def test_stop_is_fast(self):
        began = time.monotonic()
        data = self.data(self.invoke("desktop_stop"))
        self.assertLess(time.monotonic() - began, 0.5)
        self.assertEqual((data["state"], data["already"]), ("stopped", False))
        result = self.invoke("desktop_stop")
        self.assertTrue(self.data(result)["already"])
        self.assertIn("already stopped", result)

    def test_stop_ends_a_followed_task_early(self):
        self.pilot.on_say = lambda p, params: start_task(p, "long", params["text"])
        self.pilot.later(0.3, {"event": "state", "state": "stopped"})
        began = time.monotonic()
        data = self.data(self.invoke("desktop_task", {"goal": "long job", "wait_s": 10}))
        self.assertLess(time.monotonic() - began, 2)
        self.assertEqual(data["status"], "stopped")


class RobustnessTests(PilotTestCase):
    def test_partial_lines_noise_and_unknown_events(self):
        self.pilot.split_writes = True
        self.pilot.noise = True
        self.pilot.on_say = quick_script
        data = self.data(self.invoke("desktop_task", {"goal": "sort", "wait_s": 5}))
        self.assertEqual(data["status"], "done")

    def test_silent_pilot_never_blocks_past_wait_plus_grace(self):
        self.pilot.mute = True
        began = time.monotonic()
        result = self.invoke("desktop_task", {"goal": "anything", "wait_s": 1})
        self.assertLess(time.monotonic() - began, 1 + module.GRACE_S + 0.3)
        self.assertIn("not running", result)
        began = time.monotonic()
        self.invoke("desktop_status")
        self.assertLess(time.monotonic() - began, module.CALL_TIMEOUT_S + 2)

    def test_pilot_restart_mid_wait(self):
        self.pilot.on_say = lambda p, params: start_task(p, "t7", params["text"])
        threading.Timer(0.4, self.pilot.close).start()
        result = self.invoke("desktop_task", {"goal": "x", "wait_s": 5})
        data = self.data(result)
        self.assertTrue(data.get("connection_lost"))
        # The pilot comes back on the same path.
        os.unlink(self.sock)
        self.pilot = FakePilot(self.sock)
        self.assertIn("State: idle", self.invoke("desktop_status"))

    def test_huge_summary_is_bounded(self):
        def script(pilot, params):
            start_task(pilot, "h", params["text"])
            pilot.later(0.05, {"event": "task_done", "task_id": "h", "ok": True, "summary": "z" * 100000, "steps": 1})

        self.pilot.on_say = script
        result = self.invoke("desktop_task", {"goal": "big", "wait_s": 3})
        self.assertLessEqual(len(result), module.MAX_RESULT_CHARS)
        self.assertEqual(self.data(result)["status"], "done")


class NotRunningTests(unittest.TestCase):
    def setUp(self):
        self.dir = short_tempdir()
        self.sock = os.path.join(self.dir, "pilot.sock")
        self.control = module.DesktopControl(lambda: self.sock)

    def tearDown(self):
        shutil.rmtree(self.dir, ignore_errors=True)

    def check_all(self, reason):
        calls = [
            ("desktop_status", {}), ("desktop_tasks", {}), ("desktop_history", {}),
            ("desktop_wait", {"task_id": "x", "wait_s": 1}), ("desktop_task", {"goal": "x", "wait_s": 1}),
            ("desktop_redirect", {"text": "x"}), ("desktop_stop", {}),
        ]
        for name, args in calls:
            began = time.monotonic()
            result = self.control.invoke(name, args)
            self.assertLess(time.monotonic() - began, 1.5, name)
            self.assertIn("not running", result, name)
            self.assertIn(module.PILOT_START_COMMAND, result, name)
            self.assertNotIn("Traceback", result)
            data = json.loads(result.splitlines()[-1])
            self.assertEqual((data["pilot"], data["reason"]), ("not_running", reason), name)

    def test_missing_socket(self):
        self.check_all("missing")

    def test_stale_socket(self):
        stale = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        stale.bind(self.sock)
        stale.close()  # file remains, nothing listens
        self.check_all("refused")

    def test_start_hint_follows_where_the_script_runs(self):
        hint = module.start_hint(ROOT)
        self.assertTrue(hint.startswith(f"cd {ROOT} && "), hint)
        self.assertTrue(hint.endswith(module.PILOT_START_COMMAND) or "pilot package is missing" in hint, hint)
        installed = Path(self.dir, "installed")
        (installed / "pilot").mkdir(parents=True)
        (installed / "bin").mkdir()
        (installed / "bin" / "deskd").write_text("")
        hint = module.start_hint(installed)
        self.assertEqual(hint, f"cd {installed} && DESKD_BIN={installed / 'bin' / 'deskd'} {module.PILOT_START_COMMAND}")
        bare = Path(self.dir, "bare")
        bare.mkdir()
        self.assertIn("pilot package is missing", module.start_hint(bare))

    def test_env_override(self):
        old = os.environ.get(module.SOCKET_ENV)
        os.environ[module.SOCKET_ENV] = self.sock
        try:
            self.assertEqual(module.socket_path(), self.sock)
        finally:
            if old is None:
                del os.environ[module.SOCKET_ENV]
            else:
                os.environ[module.SOCKET_ENV] = old


class ArgumentTests(unittest.TestCase):
    def setUp(self):
        self.control = module.DesktopControl(lambda: "/nonexistent/pilot.sock")

    def test_rejections(self):
        bad = [
            ("desktop_task", {}),
            ("desktop_task", {"goal": ""}),
            ("desktop_task", {"goal": "   "}),
            ("desktop_task", {"goal": "x" * (module.MAX_TEXT_CHARS + 1)}),
            ("desktop_task", {"goal": "x", "wait_s": 26}),
            ("desktop_task", {"goal": "x", "wait_s": -1}),
            ("desktop_task", {"goal": "x", "wait_s": True}),
            ("desktop_task", {"goal": "x", "wait_s": "5"}),
            ("desktop_task", {"goal": 5}),
            ("desktop_task", {"goal": "x", "approve": True}),
            ("desktop_redirect", {"text": "y" * 5000}),
            ("desktop_wait", {}),
            ("desktop_tasks", {"limit": 0}),
            ("desktop_tasks", {"limit": 2.5}),
            ("desktop_stop", {"force": True}),
            ("desktop_status", []),
        ]
        for name, args in bad:
            with self.assertRaises(module.InvalidArgs, msg=f"{name} {args}"):
                self.control.invoke(name, args)
        with self.assertRaises(module.UnknownTool):
            self.control.invoke("desktop_resume", {})

    def test_goal_at_limit_is_accepted(self):
        result = self.control.invoke("desktop_task", {"goal": "x" * module.MAX_TEXT_CHARS, "wait_s": 0})
        self.assertIn("not running", result)


class JsonRpcTests(unittest.TestCase):
    def run_lines(self, lines):
        out = io.StringIO()
        server = module.Server(module.DesktopControl(lambda: "/nonexistent/pilot.sock"), out)
        server.serve(iter(line + "\n" for line in lines))
        return [json.loads(line) for line in out.getvalue().splitlines()]

    def test_calls_in_flight_are_capped_but_a_stop_always_runs(self):
        out = io.StringIO()
        release = threading.Event()

        class Slow:
            def invoke(self, name, args):
                if name != "desktop_stop":
                    release.wait(5)
                return name

        server = module.Server(Slow(), out)
        call = lambda i, name: json.dumps({"jsonrpc": "2.0", "id": i, "method": "invoke_tool", "params": {"name": name, "args": {}}})
        threads = [server.handle(call(i, "desktop_status")) for i in range(module.MAX_CALLS_IN_FLIGHT)]
        self.assertTrue(all(threads))
        self.assertIsNone(server.handle(call(100, "desktop_status")))      # over the cap: refused at once
        stop = server.handle(call(101, "desktop_stop"))                    # a stop is never refused
        stop.join(2)
        replies = {r["id"]: r for r in map(json.loads, out.getvalue().splitlines())}
        self.assertEqual(replies[100]["error"]["code"], -32000)
        self.assertEqual(replies[101]["result"], "desktop_stop")
        release.set()
        for t in threads:
            t.join(2)
        self.assertIsNotNone(server.handle(call(102, "desktop_status")))  # slots came back

    def test_malformed_input_is_survived(self):
        responses = self.run_lines([
            "this is not json",
            "[1, 2, 3]",
            '{"jsonrpc":"2.0","method":"list_tools"}',  # notification: no reply
            '{"jsonrpc":"2.0","id":1}',
            '{"jsonrpc":"2.0","id":2,"method":"frobnicate"}',
            '{"jsonrpc":"2.0","id":3,"method":"invoke_tool","params":"x"}',
            '{"jsonrpc":"2.0","id":4,"method":"invoke_tool","params":{"name":"nope","args":{}}}',
            '{"jsonrpc":"2.0","id":5,"method":"invoke_tool","params":{"name":"desktop_task","args":{"goal":"' + "g" * 3000 + '"}}}',
            '{"jsonrpc":"2.0","id":6,"method":"list_tools"}',
        ])
        by_id = {r.get("id"): r for r in responses if r.get("id") is not None}
        self.assertEqual([r["error"]["code"] for r in responses if r.get("id") is None], [-32700, -32600])
        self.assertEqual(by_id[1]["error"]["code"], -32600)
        self.assertEqual(by_id[2]["error"]["code"], -32601)
        self.assertEqual(by_id[3]["error"]["code"], -32602)
        self.assertEqual(by_id[4]["error"]["code"], -32601)
        self.assertEqual(by_id[5]["error"]["code"], -32602)
        self.assertEqual([t["name"] for t in by_id[6]["result"]["tools"]], module.TOOL_NAMES)
        self.assertEqual(len(responses), 8)

    def test_stop_is_not_queued_behind_a_long_wait(self):
        tmp = short_tempdir()
        sock = os.path.join(tmp, "pilot.sock")
        pilot = FakePilot(sock)
        pilot.on_say = lambda p, params: start_task(p, "w", params["text"])
        env = dict(os.environ, **{module.SOCKET_ENV: sock})
        process = subprocess.Popen([sys.executable, str(ENTRY)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True, env=env)
        try:
            send = lambda obj: (process.stdin.write(json.dumps(obj) + "\n"), process.stdin.flush())
            send({"jsonrpc": "2.0", "id": 1, "method": "invoke_tool", "params": {"name": "desktop_task", "args": {"goal": "long", "wait_s": 6}}})
            time.sleep(0.4)
            began = time.monotonic()
            send({"jsonrpc": "2.0", "id": 2, "method": "invoke_tool", "params": {"name": "desktop_stop", "args": {}}})
            # Both answers arrive at once: the stop's own reply, and the task
            # call, which returns early because the pilot reported "stopped".
            # Had the stop queued behind the 6 s wait, neither would be here yet.
            replies = {}
            for _ in range(2):
                reply = json.loads(process.stdout.readline())
                replies[reply["id"]] = reply
            self.assertLess(time.monotonic() - began, 1.0)
            self.assertIn('"state":"stopped"', replies[2]["result"])
            self.assertIn('"status":"stopped"', replies[1]["result"])
            process.stdin.close()
            self.assertEqual(process.wait(timeout=10), 0)
        finally:
            if process.poll() is None:
                process.kill()
            for stream in (process.stdout, process.stderr):
                stream.close()
            pilot.close()
            shutil.rmtree(tmp, ignore_errors=True)


class InstallTests(unittest.TestCase):
    """install.sh runs from a temporary copy of the plugin directory with a stand-in
    pilot package and helper, and installs into a temporary OCEAN_PLUGINS_DIR."""

    def make_checkout(self, tmp, with_helper):
        src = Path(tmp, "checkout")
        src.mkdir()
        for name in ("install.sh", "plugin.toml", "ocean-desktop-control.py"):
            shutil.copy2(ROOT / name, src / name)
        for rel in ("pilot/__init__.py", "pilot/__main__.py", "pilot/sub/mod.py",
                    "pilot/tests/test_x.py", "pilot/__pycache__/x.cpython-39.pyc", "pilot/notes.txt"):
            Path(src, rel).parent.mkdir(parents=True, exist_ok=True)
            Path(src, rel).write_text("# stand-in\n")
        if with_helper:
            helper = Path(src, "native", ".build", "release", "deskd")
            helper.parent.mkdir(parents=True)
            helper.write_text("#!/bin/sh\n")
            helper.chmod(0o755)
        return src

    def run_install(self, src, env, *args):
        return subprocess.run(["sh", str(src / "install.sh"), *args], env=env, capture_output=True, text=True, timeout=20)

    def test_install_into_temp_plugins_dir(self):
        tmp = short_tempdir()
        try:
            env = dict(os.environ, HOME=os.path.join(tmp, "home"), OCEAN_CONFIG_DIR=os.path.join(tmp, "cfg"),
                       OCEAN_PLUGINS_DIR=os.path.join(tmp, "plugins"))
            target = Path(tmp, "plugins", "ocean-desktop-control")

            # Helper not built yet: says so and how to build it.
            src = self.make_checkout(tmp, with_helper=False)
            out = self.run_install(src, env)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertIn("native helper not built yet", out.stdout)
            self.assertIn("swift build -c release", out.stdout)
            self.assertIn(f"cd '{target}' && python3 -m pilot serve", out.stdout)
            self.assertIn("restart ocean-daemon", out.stdout)
            files = sorted(str(p.relative_to(target)) for p in target.rglob("*") if p.is_file())
            self.assertEqual(files, ["ocean-desktop-control.py", "pilot/__init__.py", "pilot/__main__.py",
                                     "pilot/sub/mod.py", "plugin.toml"])
            self.assertTrue(os.access(target / "ocean-desktop-control.py", os.X_OK))
            self.assertFalse(Path(tmp, "home").exists())
            self.assertFalse(Path(tmp, "cfg").exists())

            # Helper built: copied to bin/deskd and the start command uses it.
            shutil.rmtree(src)
            src = self.make_checkout(tmp, with_helper=True)
            Path(target, "pilot", "stale.py").write_text("")
            out = self.run_install(src, env)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertTrue(os.access(target / "bin" / "deskd", os.X_OK))
            self.assertFalse(Path(target, "pilot", "stale.py").exists())
            self.assertIn(f"DESKD_BIN='{target}/bin/deskd' python3 -m pilot serve", out.stdout)

            # The installed entry script gives the start command for the install.
            spec = importlib.util.spec_from_file_location("installed_plugin", target / "ocean-desktop-control.py")
            installed = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(installed)
            self.assertEqual(installed.PLUGIN_DIR, target.resolve())
            self.assertIn(f"DESKD_BIN={target.resolve()}/bin/deskd", installed.start_hint())

            # A foreign package in the target directory is never overwritten.
            (target / "plugin.toml").write_text('name = "someone-else"\nversion = "1"\nentry = "x"\n')
            out = self.run_install(src, env)
            self.assertNotEqual(out.returncode, 0)
            self.assertIn("someone-else", (target / "plugin.toml").read_text())
            (target / "plugin.toml").unlink()

            out = self.run_install(src, env, "uninstall")
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertFalse(target.exists())
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
