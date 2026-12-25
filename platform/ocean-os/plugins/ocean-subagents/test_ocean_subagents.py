import importlib.util
import fcntl
import json
import os
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).parent
SPEC = importlib.util.spec_from_file_location("ocean_subagents", ROOT / "ocean-subagents.py")
module = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(module)

WORKER_TOOLS = ["read", "ls", "grep", "glob", "lsp", "web_fetch", "bash", "edit", "write", "hashline_edit"]
TERMINAL_REQUEST_STATES = {"completed", "errored", "cancelled"}


class FakeDaemon:
    """Loopback stand-in for the daemon routes the plugin calls.

    It mirrors the real control contract where that contract matters to the
    plugin: the request registry is volatile, cancelling an unknown or finished
    request answers HTTP 200 with `ok:false`, an accepted cancel only moves the
    request to `cancelling`, and an unknown session is a 404.
    """

    def __init__(self):
        self.lock = threading.Lock()
        self.requests = {}
        self.sessions = {}
        self.permissions = {}
        self.decisions = []
        self.payloads = []
        self.cancel_calls = []
        # (status, body) to answer the next cancels with, instead of the
        # contract above; the request is left untouched. Bodies may be bytes.
        self.cancel_reply = None
        # Called with the request id before a cancel is processed, so a test
        # can let the request finish in the window after the plugin's refresh.
        self.before_cancel = None
        # Called just before a response is written, after the daemon state it
        # reports was read, so a test can hold a response in flight while a
        # newer turn replaces the one it describes.
        self.before_cancel_reply = None
        self.before_requests_reply = None
        self.before_session_reply = None
        # (status, body) to answer the next turn POSTs with. A body with
        # `ok:false` registers nothing, like a refusal before registration.
        self.turn_reply = None
        # Called with the payload while an accepted turn's response is held.
        self.before_turn_reply = None
        self.unavailable = False
        self.sessions_unreadable = False
        self.requests_malformed = False
        self.requests_reply = None
        self.session_claims_active = {}
        self.worker = {"config": {"tools": list(WORKER_TOOLS)}, "tools": []}
        self.models = [
            {"id": "deepseek-v4-pro", "ready": True},
            {"id": "gpt-5.5", "ready": True},
            {"id": "glm-5.3", "ready": False},
        ]
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def read_json(self):
                length = int(self.headers.get("Content-Length", "0"))
                return json.loads(self.rfile.read(length) or b"{}")

            def reply(self, status, body):
                encoded = body if isinstance(body, bytes) else json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def do_POST(self):
                if owner.unavailable:
                    self.reply(503, {"ok": False})
                    return
                if self.path == "/v1/agent/turns":
                    payload = self.read_json()
                    with owner.lock:
                        turn_id = str(uuid.uuid4())
                        session_id = payload.get("session_id") or str(uuid.uuid4())
                        owner.payloads.append(payload)
                        status, body = owner.turn_reply or (
                            202,
                            {
                                "ok": True,
                                "turn_id": turn_id,
                                "session_id": session_id,
                                "status": "running",
                                "event_id_prefix": turn_id[:8],
                            },
                        )
                        if not (isinstance(body, dict) and body.get("ok") is False):
                            owner.requests[turn_id] = {
                                "request_id": turn_id,
                                "session_id": session_id,
                                "state": "running",
                                "message": "agent turn running",
                            }
                            # The daemon saves the accepted prompt before any
                            # provider call.
                            owner.sessions.setdefault(session_id, []).append(
                                {"role": "user", "text": payload["prompt"]}
                            )
                    if owner.before_turn_reply is not None:
                        owner.before_turn_reply(payload)
                    self.reply(status, body)
                    return
                if self.path.startswith("/v1/requests/") and self.path.endswith("/cancel"):
                    request_id = self.path.split("/")[3]
                    if owner.before_cancel is not None:
                        owner.before_cancel(request_id)
                    with owner.lock:
                        owner.cancel_calls.append(request_id)
                        request = owner.requests.get(request_id)
                        if owner.cancel_reply is not None:
                            status, body = owner.cancel_reply
                        elif request is None:
                            status, body = 200, {
                                "ok": False,
                                "request_id": request_id,
                                "state": "errored",
                                "message": "request not found",
                            }
                        elif request["state"] in TERMINAL_REQUEST_STATES:
                            status, body = 200, {
                                "ok": False,
                                "request_id": request_id,
                                "state": request["state"],
                                "message": "request is already terminal; cancel ignored",
                            }
                        else:
                            request["state"] = "cancelling"
                            request["message"] = "cancel requested; cancellation token sent"
                            status, body = 200, {
                                "ok": True,
                                "request_id": request_id,
                                "state": "cancelling",
                                "message": "cancel requested; runtime cancellation token signalled",
                            }
                    if owner.before_cancel_reply is not None:
                        owner.before_cancel_reply(request_id)
                    self.reply(status, body)
                    return
                if self.path.startswith("/v1/permissions/") and self.path.endswith("/decision"):
                    permission_id = self.path.split("/")[3]
                    payload = self.read_json()
                    with owner.lock:
                        permission = owner.permissions.get(permission_id)
                        if permission is None:
                            self.reply(404, {"ok": False})
                            return
                        request = owner.requests[permission["request_id"]]
                        expected = next(
                            item["decision_token"]
                            for item in owner.payloads
                            if item.get("session_id", request["session_id"])
                            == request["session_id"]
                        )
                        if payload.get("decision_token") != expected:
                            self.reply(403, {"ok": False})
                            return
                        owner.decisions.append(payload)
                        del owner.permissions[permission_id]
                        request["state"] = "running"
                        request.pop("permission_id", None)
                    self.reply(200, {"ok": True, "message": "permission resolved"})
                    return
                self.reply(404, {"ok": False})

            def do_GET(self):
                if owner.unavailable:
                    self.reply(503, {"ok": False})
                    return
                if self.path == "/v1/requests":
                    with owner.lock:
                        requests = [dict(item) for item in owner.requests.values()]
                    if owner.requests_malformed:
                        requests = None
                    if owner.before_requests_reply is not None:
                        owner.before_requests_reply(requests)
                    status, body = owner.requests_reply or (200, {"ok": True, "requests": requests})
                    self.reply(status, body)
                    return
                if self.path == "/v1/permissions":
                    with owner.lock:
                        permissions = list(owner.permissions.values())
                    self.reply(200, {"ok": True, "permissions": permissions})
                    return
                if self.path == "/v1/models":
                    self.reply(200, {"ok": True, "models": owner.models})
                    return
                if self.path == f"/v1/agents/{module.WORKER_AGENT}":
                    if owner.worker is None:
                        self.reply(200, {"ok": False, "error": "agent not found"})
                    else:
                        self.reply(200, {"ok": True, "agent": owner.worker})
                    return
                if self.path.startswith("/v1/sessions/"):
                    session_id, _, query = self.path.rsplit("/", 1)[1].partition("?")
                    limit = int(urllib.parse.parse_qs(query)["limit"][0])
                    if owner.sessions_unreadable:
                        self.reply(500, {"ok": False, "error": "session could not be read"})
                        return
                    with owner.lock:
                        if session_id not in owner.sessions:
                            self.reply(404, {"ok": False, "error": "session not found"})
                            return
                        transcript = list(owner.sessions[session_id])[-limit:]
                        active = [
                            item["request_id"]
                            for item in owner.requests.values()
                            if item["session_id"] == session_id
                            and item["state"] not in TERMINAL_REQUEST_STATES
                        ] + owner.session_claims_active.get(session_id, [])
                    if owner.before_session_reply is not None:
                        owner.before_session_reply(session_id)
                    self.reply(
                        200,
                        {
                            "ok": True,
                            "session": {
                                "id": session_id,
                                "transcript": transcript,
                                "active_requests": active,
                            },
                        },
                    )
                    return
                self.reply(404, {"ok": False})

            def log_message(self, *_args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def url(self):
        host, port = self.server.server_address
        return f"http://{host}:{port}"

    def add_permission(self, request_id, tool="bash", args=None):
        permission_id = str(uuid.uuid4())
        with self.lock:
            request = self.requests[request_id]
            self.permissions[permission_id] = {
                "permission_id": permission_id,
                "request_id": request_id,
                "session_id": request["session_id"],
                "tool": tool,
                "reason": "test permission",
                "args": args or {"command": "true"},
                "created_at": "2026-07-29T12:00:00Z",
            }
            request["state"] = "waiting_for_permission"
            request["permission_id"] = permission_id
        return permission_id

    def complete(self, request_id, output="worker result", finished_at="2026-07-29T12:00:00Z"):
        with self.lock:
            request = self.requests[request_id]
            request.update(
                state="completed",
                message="prompt completed",
                finished_at=finished_at,
            )
            self.sessions[request["session_id"]].append(
                {"role": "assistant", "text": output}
            )

    def fail(self, request_id, message):
        with self.lock:
            self.requests[request_id].update(
                state="errored", message=message, finished_at="2026-07-29T12:00:00Z"
            )

    def finish_cancel(self, request_id):
        with self.lock:
            self.requests[request_id].update(
                state="cancelled", message="cancelled", finished_at="2026-07-29T12:00:00Z"
            )

    def say(self, request_id, text):
        with self.lock:
            session_id = self.requests[request_id]["session_id"]
            self.sessions[session_id].append({"role": "assistant", "text": text})

    def forget_requests(self):
        """What a daemon restart, or registry eviction, does to every request."""
        with self.lock:
            self.requests.clear()

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_args):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)


class ReplyBarrier:
    """Hold the first response it is called for until released. Later calls
    pass straight through. No daemon or store lock is held while waiting."""

    def __init__(self):
        self.lock = threading.Lock()
        self.claimed = False
        self.entered = threading.Event()
        self.release = threading.Event()

    def __call__(self, *_args):
        with self.lock:
            if self.claimed:
                return
            self.claimed = True
        self.entered.set()
        if not self.release.wait(timeout=5):
            raise RuntimeError("reply barrier was never released")


def wait_until(predicate, timeout=3.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.02)
    return predicate()


class OceanSubagentTests(unittest.TestCase):
    def setUp(self):
        # Runs in these tests are seconds old; the out-of-order-read grace would
        # otherwise hide every lost-request path.
        patcher = mock.patch.object(module, "LOST_GRACE_SECONDS", 0)
        patcher.start()
        self.addCleanup(patcher.stop)

    def manager(self, root, daemon):
        return module.Subagents(
            module.DaemonClient(daemon.url), module.JsonStore(Path(root) / "state")
        )

    def stored(self, root, run_id):
        return json.loads((Path(root) / "state/runs.json").read_text())["runs"][run_id]

    def unwatched_run(self, manager, root, task="unwatched"):
        """A run whose elapsed-time watchdog is not armed, so a test controls
        exactly when, and against which request, the watchdog fires."""
        with mock.patch.object(manager, "_start_watchdog"):
            return manager.spawn({"task": task, "cwd": root})

    def expire_watchdog(self, manager, run):
        """Arm the run's watchdog with its ceiling already passed and return
        the stored run once that watchdog thread has finished."""
        manager.store.update(run["run_id"], started_at="2000-01-01T00:00:00Z", timeout_seconds=30)
        manager._start_watchdog(run["run_id"])
        key = (run["run_id"], run["turn_id"])
        self.assertTrue(wait_until(lambda: key not in manager.watchdogs), "watchdog did not finish")
        return manager.store.get(run["run_id"])

    def wire_responses(self, root, daemon, messages):
        """Drive the real plugin executable over stdio against the loopback
        daemon and return its JSON-RPC responses."""
        env = dict(
            os.environ,
            OCEAN_DAEMON_URL=daemon.url,
            OCEAN_SUBAGENT_STATE_DIR=str(Path(root) / "state"),
        )
        process = subprocess.run(
            [sys.executable, str(ROOT / "ocean-subagents.py")],
            input="".join(json.dumps(message) + "\n" for message in messages),
            capture_output=True,
            text=True,
            env=env,
            timeout=10,
            check=True,
        )
        self.assertEqual(process.stderr, "")
        return [json.loads(line) for line in process.stdout.splitlines()]

    def observe_while_replaced(self, operation, barrier, publish):
        """Run `operation` in a thread until its daemon response is held at
        `barrier`, run `publish` meanwhile, then let the response land.
        Returns (publish result, operation result)."""
        result = {}

        def observe():
            try:
                result["value"] = operation()
            except Exception as error:  # surfaced below on the test thread
                result["error"] = error

        thread = threading.Thread(target=observe, daemon=True)
        thread.start()
        try:
            self.assertTrue(barrier.entered.wait(timeout=3), "response never reached the barrier")
            published = publish()
        finally:
            barrier.release.set()
            thread.join(timeout=5)
        self.assertFalse(thread.is_alive(), "held operation did not finish")
        if "error" in result:
            raise result["error"]
        return published, result["value"]

    def follow_up_snapshot(self, manager, run):
        """Send an explicit follow-up and return it with the stored run and
        the exact state bytes right after it was published."""
        with mock.patch.object(manager, "_start_watchdog"):
            followed = manager.send({"run_id": run["run_id"], "message": "explicit second turn"})
        return followed, manager.store.get(run["run_id"]), manager.store.path.read_bytes()

    def completed_run(self, manager, root, daemon):
        run = self.unwatched_run(manager, root, "finished target")
        daemon.complete(run["turn_id"], "retained result")
        manager.refresh(run["run_id"])
        return manager.store.get(run["run_id"])

    def overlapping_admissions(self, daemon, first, second):
        """Hold the first admission's accepted turn POST, start the second
        meanwhile, and return both outcomes (results or PluginErrors). The
        second must not reach the daemon while the first is unpublished."""
        barrier = ReplyBarrier()
        second_dispatched = threading.Event()
        second_started = threading.Event()
        results = []
        results_lock = threading.Lock()

        def hold(payload):
            if barrier.entered.is_set():
                second_dispatched.set()
            barrier(payload)

        def call(operation, started=None):
            if started is not None:
                started.set()
            try:
                result = operation()
            except module.PluginError as error:
                result = error
            with results_lock:
                results.append(result)

        daemon.before_turn_reply = hold
        first_thread = threading.Thread(target=call, args=(first,), daemon=True)
        second_thread = threading.Thread(target=call, args=(second, second_started), daemon=True)
        first_thread.start()
        try:
            self.assertTrue(barrier.entered.wait(timeout=3), "first dispatch never reached the daemon")
            second_thread.start()
            self.assertTrue(second_started.wait(timeout=3))
            self.assertFalse(
                second_dispatched.wait(timeout=0.3),
                "a second admission dispatched while the first was unpublished",
            )
        finally:
            barrier.release.set()
            first_thread.join(timeout=5)
            if second_thread.ident is not None:
                second_thread.join(timeout=5)
            daemon.before_turn_reply = None
        self.assertFalse(first_thread.is_alive() or second_thread.is_alive())
        return results

    @staticmethod
    def rpc(message_id, name, **args):
        return {
            "jsonrpc": "2.0",
            "id": message_id,
            "method": "invoke_tool",
            "params": {"name": name, "args": args},
        }

    def test_manifest_and_live_tools_match(self):
        manifest = tomllib.loads((ROOT / "plugin.toml").read_text())
        declared = [
            (tool["name"], tool["description"], tool["input_schema"], tool["writes_files"])
            for tool in manifest["tool"]
        ]
        live = [
            (tool["name"], tool["description"], tool["inputSchema"], tool["writesFiles"])
            for tool in module.TOOLS
        ]
        self.assertEqual(declared, live)
        # The children write under chats of their own.
        self.assertFalse(any(writes_files for *_, writes_files in live))

    def test_spawn_returns_the_local_run_id_not_a_daemon_ack_field(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "identify this child", "cwd": root})
            dispatch = manager.store.dispatches()[0]
            self.assertEqual(run["run_id"], dispatch["run_id"])
            self.assertEqual(run["turn_id"], dispatch["request_id"])
            self.assertEqual(run["session_id"], daemon.requests[run["turn_id"]]["session_id"])
            self.assertEqual(manager.store.get(run["run_id"])["request_id"], run["turn_id"])
            self.assertEqual(len(daemon.payloads), 1)

    def test_legacy_adoption_refuses_before_daemon_io_or_state_write(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            state = Path(root) / "state"
            state.mkdir()
            path = state / "runs.json"
            original = json.dumps({"schema_version": 1, "runs": {}})
            path.write_text(original)
            with self.assertRaisesRegex(module.PluginError, "host quiescence"):
                self.manager(root, daemon)
            with mock.patch.dict(os.environ, {"OCEAN_SUBAGENT_STATE_DIR": str(state)}):
                with self.assertRaisesRegex(module.PluginError, "host quiescence"):
                    module.build_manager()
                with self.assertRaisesRegex(module.PluginError, "host quiescence"):
                    module.main(["--check"])
            self.assertEqual(path.read_text(), original)
            self.assertEqual(daemon.payloads, [])

    def test_unknown_dispatch_hold_survives_reload(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            daemon.turn_reply = (202, b"lost acknowledgement")
            with self.assertRaises(module.PluginError):
                manager.spawn({"task": "unknown outcome", "cwd": root})
            dispatches = manager.store.dispatches()
            self.assertEqual(dispatches[0]["phase"], "unresolved")
            restarted = self.manager(root, daemon)
            self.assertEqual(restarted.store.dispatches(), dispatches)
            with mock.patch.object(module, "MAX_ACTIVE", 1):
                with self.assertRaises(module.PluginError):
                    restarted.spawn({"task": "must not replace unknown work", "cwd": root})
            self.assertEqual(len(daemon.payloads), 1)

    def test_accepted_publication_is_atomic_across_restart(self):
        for follow_up in (False, True):
            with self.subTest(follow_up=follow_up), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                prior = None
                if follow_up:
                    prior = manager.spawn({"task": "predecessor", "cwd": root})
                    daemon.complete(prior["turn_id"], "done")
                    manager.refresh(prior["run_id"])
                write = manager.store._write_locked

                def die_after_publication():
                    write()
                    if any(run["status"] == "running" for run in manager.store.all()):
                        raise SystemExit("simulated death after durable publication")

                with mock.patch.object(manager.store, "_write_locked", side_effect=die_after_publication):
                    with self.assertRaises(SystemExit):
                        if follow_up:
                            manager.send({"run_id": prior["run_id"], "message": "next"})
                        else:
                            manager.spawn({"task": "new", "cwd": root})
                restarted = self.manager(root, daemon)
                run = restarted.store.all()[0]
                dispatch = next(item for item in restarted.store.dispatches()
                                if item["request_id"] == run["request_id"])
                self.assertEqual(dispatch["phase"], "accepted")
                self.assertFalse(any(item["phase"] in module.UNRESOLVED_PHASES
                                     for item in restarted.store.dispatches()))
                daemon.complete(run["request_id"], "done")
                restarted.refresh(run["run_id"])
                with mock.patch.object(module, "MAX_ACTIVE", 1):
                    restarted.spawn({"task": "capacity released", "cwd": root})

    def test_follow_ups_compact_accepted_dispatches_and_preserve_holds(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "first", "cwd": root})
            holds = [
                {"dispatch_id": phase, "run_id": phase, "phase": phase}
                for phase in sorted(module.UNRESOLVED_PHASES)
            ]
            for hold in holds:
                manager.store.record_dispatch(hold)
            refusal = {"dispatch_id": "refused", "run_id": "refused", "phase": "refused"}
            manager.store.record_dispatch(refusal)
            for number in range(10):
                daemon.complete(run["turn_id"], "done")
                manager.refresh(run["run_id"])
                run = manager.send({"run_id": run["run_id"], "message": f"next {number}"})
                accepted = manager.store.dispatches("accepted")
                self.assertEqual(len(accepted), 1)
                self.assertEqual(accepted[0]["request_id"], run["turn_id"])
                self.assertEqual(len(manager.store.all()), 1)
            restarted = self.manager(root, daemon)
            self.assertCountEqual(restarted.store.dispatches(), manager.store.dispatches())
            self.assertEqual(len(restarted.store.dispatches()), 2 + len(holds))
            self.assertEqual(restarted.store.dispatches("refused"), [refusal])
            for hold in holds:
                self.assertEqual(restarted.store.dispatches(hold["phase"]), [hold])
            self.assertEqual(len(daemon.payloads), 11)

    def test_refusal_retention_is_bounded_without_run_insertions(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            manager.store.record_dispatch({
                "dispatch_id": "unknown", "run_id": "unknown", "phase": "unresolved"
            })
            daemon.turn_reply = (400, {"ok": False, "error": "refused"})
            with mock.patch.object(module, "MAX_RETAINED_REFUSALS", 3):
                for _ in range(10):
                    with self.assertRaises(module.DispatchRefused):
                        manager.spawn({"task": "refused", "cwd": root})
            restarted = self.manager(root, daemon)
            self.assertEqual(restarted.store.all(), [])
            self.assertEqual(len(restarted.store.dispatches("refused")), 3)
            self.assertEqual(len(restarted.store.dispatches("unresolved")), 1)

    def test_spawn_enforces_timeout_without_a_lifecycle_read(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            # Accelerate only the ceiling, leaving the real watchdog and
            # daemon cancellation path intact; no parent refresh/list occurs.
            with mock.patch.object(module, "validate_timeout", return_value=0.05):
                run = manager.spawn({"task": "bounded child", "cwd": root})
            self.assertTrue(wait_until(
                lambda: manager.store.get(run["run_id"])["status"] == "cancelling"
            ))
            self.assertEqual(daemon.cancel_calls, [run["turn_id"]])
            self.assertIn("elapsed-time ceiling", manager.store.get(run["run_id"])["error"])
            self.assertTrue(wait_until(lambda: not manager.watchdogs))

    def test_spawn_is_real_child_turn_and_completion_returns_output(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn(
                {
                    "task": "Inspect the repository",
                    "role": "reviewer",
                    "cwd": root,
                    "model": "deepseek-v4-pro",
                }
            )
            self.assertEqual(run["status"], "running")
            payload = daemon.payloads[-1]
            self.assertEqual(payload["agent"], module.WORKER_AGENT)
            self.assertEqual(payload["client_type"], "ocean-subagent")
            self.assertEqual(payload["model_id"], "deepseek-v4-pro")
            self.assertNotIn("thinking_level", payload)
            self.assertGreaterEqual(len(payload["decision_token"]), 48)
            self.assertIn("Do not delegate", payload["prompt"])

            daemon.complete(run["turn_id"], "review complete")
            finished = manager.refresh(run["run_id"])
            self.assertEqual(finished["status"], "completed")
            self.assertEqual(finished["output"], "review complete")
            self.assertNotIn("result", finished)
            self.assertNotIn("raw_output", finished)
            self.assertEqual(self.stored(root, run["run_id"])["session_id"], run["session_id"])

    def test_structured_results_over_stdio_survive_reload_and_follow_up(self):
        with tempfile.TemporaryDirectory() as root:
            client = mock.Mock(spec=module.DaemonClient)
            client.url = "http://127.0.0.1:1"
            client.worker_agent.return_value = {"ok": True, "agent": {"tools": ["read"]}}
            client.start_turn.side_effect = [
                {"turn_id": "first", "session_id": "child"},
                {"turn_id": "second", "session_id": "child"},
            ]
            client.request_status.return_value = {"state": "completed"}
            state = Path(root) / "state"
            manager = module.Subagents(client, module.JsonStore(state))
            args = {"task": "review", "cwd": root, "result_format": "structured_v1"}
            with self.assertRaisesRegex(module.PluginError, "result_format"):
                manager.invoke("spawn", dict(args, result_format="structured_v2"))
            client.start_turn.assert_not_called()
            run = manager.invoke("spawn", args)
            self.assertEqual(manager.store.get(run["run_id"])["result_format"], "structured_v1")
            accepted = manager.store.dispatches("accepted")
            self.assertEqual(len(accepted), 1)
            self.assertEqual(accepted[0]["request_id"], "first")
            prompt = client.start_turn.call_args.args[0]
            self.assertIn('"kind": "success"', prompt)
            self.assertIn("normal permission gates", prompt)
            self.assertIsNone(run["result"])
            self.assertIsNone(run["raw_output"])

            success = {"version": 1, "kind": "success", "summary": "reviewed and verified"}
            raw = "  " + json.dumps(success) + "\n"
            client.session_detail.side_effect = module.PluginError("fixture session unavailable")
            settled = manager.invoke("status", {"run_id": run["run_id"]})
            self.assertEqual(settled["status"], "completed")
            self.assertIsNone(settled["result"])
            client.session_detail.side_effect = None
            client.session_detail.return_value = {
                "transcript": [{"role": "user", "text": prompt}, {"role": "assistant", "text": raw}]
            }
            finished = manager.invoke("wait", {"run_id": run["run_id"], "timeout_seconds": 0})
            self.assertEqual(finished["status"], "completed")
            self.assertEqual(finished["result"], success)
            self.assertEqual(finished["raw_output"], {"text": raw, "truncated": False})
            self.assertIsNone(finished["output"])

            (response,) = self.wire_responses(
                root, client, [self.rpc(1, "status", run_id=run["run_id"])]
            )
            self.assertEqual(response["result"], finished)
            reloaded = module.Subagents(client, module.JsonStore(state))
            self.assertEqual(reloaded.refresh(run["run_id"]), finished)
            followed = reloaded.send({"run_id": run["run_id"], "message": "check again"})
            self.assertIsNone(followed["result"])
            self.assertIsNone(followed["raw_output"])
            self.assertEqual(followed["session_id"], run["session_id"])
            persisted = module.JsonStore(state).get(run["run_id"])
            self.assertEqual(persisted["result_format"], "structured_v1")
            self.assertIsNone(persisted["result"])
            self.assertIsNone(persisted["raw_output"])
            accepted = reloaded.store.dispatches("accepted")
            self.assertEqual(len(accepted), 1)
            self.assertEqual(accepted[0]["request_id"], "second")
            follow_up_prompt = client.start_turn.call_args.args[0]
            self.assertIn('"kind": "failure"', follow_up_prompt)
            failure = {"version": 1, "kind": "failure", "message": "fixture unavailable"}
            client.session_detail.return_value["transcript"].extend([
                {"role": "user", "text": follow_up_prompt},
                {"role": "assistant", "text": json.dumps(failure)},
            ])
            collected = reloaded.refresh(run["run_id"])
            self.assertEqual(collected["status"], "completed")
            self.assertEqual(collected["result"], failure)
            client.decide_permission.assert_not_called()
            client.cancel.assert_not_called()

    def test_structured_results_reject_invalid_payloads_and_preserve_bounded_raw_output(self):
        valid = '{"version":1,"kind":"success","summary":"ok"}'
        fixtures = [
            (" {", "invalid_json"),
            (f"```json\n{valid}\n```", "invalid_json"),
            ('{"version":1,"version":1,"kind":"success","summary":"ok"}', "invalid_json"),
            ('{"version":NaN,"kind":"success","summary":"ok"}', "invalid_json"),
            ("null", "invalid_schema"),
            (valid.replace('"ok"', "42"), "invalid_schema"),
            (valid.replace('"ok"', '""'), "invalid_schema"),
            (valid.replace('"ok"', '"\\ud800"'), "invalid_schema"),
            (valid.replace('"ok"', json.dumps("é" * 2001)), "invalid_schema"),
            (valid.replace('"summary"', '"message"'), "invalid_schema"),
            (valid.replace('"success"', '"validation_error"'), "invalid_schema"),
            (valid.replace(":1", ":true"), "invalid_schema"),
            (valid.replace(":1", ":1.0"), "invalid_schema"),
            (valid.replace(":1", ":2"), "unsupported_version"),
            (valid.replace('"ok"', "[" * 40 + "0" + "]" * 40), "invalid_schema"),
            ("[" * 2000 + "0" + "]" * 2000, "invalid_schema"),
            (valid[:-1] + ',"tool":"bash","decision":"allow_session"}', "invalid_schema"),
            (valid.ljust(module.MAX_OUTPUT_BYTES) + " ", "output_too_large"),
            (" " + "é" * module.MAX_OUTPUT_BYTES, "output_too_large"),
        ]
        run = {"result_format": "structured_v1"}
        for raw, code in fixtures:
            with self.subTest(code=code, raw=raw[:80]):
                session = {"transcript": [{"role": "assistant", "text": raw}]}
                fields = module.Subagents._output_fields(run, "completed", session)
                self.assertEqual(
                    fields["result"], {"version": 1, "kind": "validation_error", "code": code}
                )
                encoded = raw.encode()
                self.assertEqual(fields["raw_output"], {
                    "text": encoded[:module.MAX_OUTPUT_BYTES].decode(errors="ignore"),
                    "truncated": len(encoded) > module.MAX_OUTPUT_BYTES,
                })

    def test_structured_output_requires_a_final_assistant_reply_and_daemon_completion(self):
        run = {"result_format": "structured_v1"}
        valid = '{"version":1,"kind":"success","summary":"partial"}'
        assistant = {"role": "assistant", "text": valid}
        for role, expected_raw in (("assistant", ""), ("tool", valid), ("user", None)):
            final = {"role": role, "text": "" if role == "assistant" else "not assistant output"}
            session = {"transcript": [assistant, final]}
            fields = module.Subagents._output_fields(run, "completed", session)
            self.assertEqual(fields["result"]["code"], "missing_output")
            if expected_raw is None:
                self.assertNotIn("raw_output", fields)
            else:
                self.assertEqual(fields["raw_output"], {"text": expected_raw, "truncated": False})

        session = {"transcript": [assistant]}
        for state in ("lost", "failed", "cancelled"):
            fields = module.Subagents._output_fields(run, state, session)
            self.assertIsNone(fields["result"])
            self.assertEqual(fields["raw_output"], {"text": valid, "truncated": False})

    def test_legacy_text_without_a_structured_result_format_keeps_its_output(self):
        session = {"transcript": [
            {"role": "user", "text": "report"},
            {"role": "assistant", "text": "  legacy report\n"},
            {"role": "assistant", "text": ""},
        ]}
        for run in ({}, {"result_format": "text"}):
            fields = module.Subagents._output_fields(run, "completed", session)
            self.assertEqual(fields, {"output": "  legacy report\n"})

    def test_a_runtime_note_does_not_hide_the_output_of_a_stopped_turn(self):
        session = {"transcript": [
            {"role": "assistant", "text": "an earlier turn"},
            {"role": "user", "text": "", "images": [{"mime_type": "image/png"}]},
            {"role": "assistant", "text": "found the cause"},
            {"role": "tool", "text": "output"},
            {"role": "user", "text": ""},
        ]}
        fields = module.Subagents._output_fields({}, "failed", session)
        self.assertEqual(fields, {"output": "found the cause"})
        del session["transcript"][2]
        self.assertEqual(module.Subagents._output_fields({}, "failed", session), {})

    def test_follow_up_reuses_session_and_cancel_uses_turn_id(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "first", "cwd": root, "thinking_level": "max"})
            self.assertEqual(daemon.payloads[-1]["thinking_level"], "max")
            daemon.complete(run["turn_id"])
            manager.refresh(run["run_id"])

            followed = manager.send({"run_id": run["run_id"], "message": "second"})
            self.assertEqual(followed["session_id"], run["session_id"])
            self.assertEqual(daemon.payloads[-1]["session_id"], run["session_id"])
            self.assertEqual(daemon.payloads[-1]["thinking_level"], "max")
            cancelling = manager.cancel({"run_id": run["run_id"]})
            self.assertEqual(cancelling["status"], "cancelling")
            self.assertEqual(daemon.cancel_calls, [followed["turn_id"]])
            daemon.finish_cancel(followed["turn_id"])
            cancelled = manager.refresh(run["run_id"])
            self.assertEqual(cancelled["status"], "cancelled")

    def test_thinking_level_is_validated(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            with self.assertRaisesRegex(module.PluginError, "thinking_level must be one of"):
                manager.spawn({"task": "bad effort", "cwd": root, "thinking_level": "turbo"})
            self.assertEqual(daemon.payloads, [])
            manager.spawn({"task": "blank effort", "cwd": root, "thinking_level": ""})
            self.assertNotIn("thinking_level", daemon.payloads[-1])

    def test_child_permissions_are_scoped_and_token_bound(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "permission test", "cwd": root})
            permission_id = daemon.add_permission(run["turn_id"], "bash")
            pending = manager.permissions({"run_id": run["run_id"]})
            self.assertEqual(pending["status"], "waiting_for_permission")
            self.assertEqual(pending["permissions"][0]["permission_id"], permission_id)
            with self.assertRaisesRegex(module.PluginError, "expected_tool"):
                manager.decide(
                    {
                        "run_id": run["run_id"],
                        "permission_id": permission_id,
                        "expected_tool": "write",
                        "decision": "allow",
                    }
                )
            resolved = manager.decide(
                {
                    "run_id": run["run_id"],
                    "permission_id": permission_id,
                    "expected_tool": "bash",
                    "decision": "allow_session",
                }
            )
            self.assertTrue(resolved["ok"])
            self.assertEqual(daemon.decisions[0]["decision"], "allow_session")
            self.assertIn("decision_token", self.stored(root, run["run_id"]))

    def test_wait_refreshes_terminal_state(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "wait test", "cwd": root})
            daemon.complete(run["turn_id"], "done")
            result = manager.wait({"run_id": run["run_id"], "timeout_seconds": 1})
            self.assertEqual(result["status"], "completed")
            self.assertEqual(result["output"], "done")

    def test_wait_reports_each_permission_prompt_once(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "needs approval", "cwd": root})
            threading.Timer(0.2, daemon.add_permission, args=(run["turn_id"],)).start()
            started = time.monotonic()
            result = manager.wait({"run_id": run["run_id"], "timeout_seconds": 10})
            self.assertEqual(result["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 5)

            # Still the same prompt: a second wait keeps its full budget
            # instead of returning at once and burning the parent's rounds.
            started = time.monotonic()
            result = manager.wait({"run_id": run["run_id"], "timeout_seconds": 0.6})
            self.assertEqual(result["status"], "waiting_for_permission")
            self.assertGreaterEqual(time.monotonic() - started, 0.5)

            # The parent decides, and the child raises another prompt before
            # the next wait begins. That one is new, so it is reported at once
            # even though the wait starts with the run already blocked.
            first = manager.permissions({"run_id": run["run_id"]})["permissions"][0]
            manager.decide(
                {
                    "run_id": run["run_id"],
                    "permission_id": first["permission_id"],
                    "expected_tool": "bash",
                    "decision": "allow",
                }
            )
            daemon.add_permission(run["turn_id"], "write")
            started = time.monotonic()
            result = manager.wait({"run_id": run["run_id"], "timeout_seconds": 10})
            self.assertEqual(result["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 5)

            # Listing prompts reports them too.
            pending = manager.permissions({"run_id": run["run_id"]})["permissions"][0]
            manager.decide(
                {
                    "run_id": run["run_id"],
                    "permission_id": pending["permission_id"],
                    "expected_tool": "write",
                    "decision": "allow",
                }
            )
            daemon.add_permission(run["turn_id"], "edit")
            manager.permissions({"run_id": run["run_id"]})
            started = time.monotonic()
            manager.wait({"run_id": run["run_id"], "timeout_seconds": 0.6})
            self.assertGreaterEqual(time.monotonic() - started, 0.5)

    def test_a_repeated_identical_tool_call_is_reported_again(self):
        # The daemon mints one permission id per (tool, arguments) within a
        # turn, so a child that re-runs the same command raises a prompt with
        # an id the parent has already seen.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "runs the tests twice", "cwd": root})
            reused = daemon.add_permission(run["turn_id"], "bash")
            first = manager.wait({"run_id": run["run_id"], "timeout_seconds": 10})
            self.assertEqual(first["status"], "waiting_for_permission")
            manager.decide(
                {
                    "run_id": run["run_id"],
                    "permission_id": reused,
                    "expected_tool": "bash",
                    "decision": "allow",
                }
            )

            # The same call again: same id, new prompt.
            with daemon.lock:
                request = daemon.requests[run["turn_id"]]
                daemon.permissions[reused] = {
                    "permission_id": reused,
                    "request_id": run["turn_id"],
                    "session_id": request["session_id"],
                    "tool": "bash",
                    "reason": "test permission",
                    "args": {"command": "true"},
                    "created_at": "2026-07-29T12:00:01Z",
                }
                request["state"] = "waiting_for_permission"
                request["permission_id"] = reused
            started = time.monotonic()
            again = manager.wait({"run_id": run["run_id"], "timeout_seconds": 10})
            self.assertEqual(again["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 5)

    def test_a_prompt_answered_elsewhere_and_raised_again_is_reported_again(self):
        # Another client can answer a child's prompt, so `decide` never runs
        # here. Seeing the run move on is what forgets the report.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "approved from the cockpit", "cwd": root})
            reused = daemon.add_permission(run["turn_id"], "bash")
            first = manager.wait({"run_id": run["run_id"], "timeout_seconds": 10})
            self.assertEqual(first["status"], "waiting_for_permission")
            with daemon.lock:
                prompt = daemon.permissions.pop(reused)
                request = daemon.requests[run["turn_id"]]
                request["state"] = "running"
                request.pop("permission_id", None)
            self.assertEqual(manager.refresh(run["run_id"])["status"], "running")

            with daemon.lock:
                daemon.permissions[reused] = prompt
                request["state"] = "waiting_for_permission"
                request["permission_id"] = reused
            started = time.monotonic()
            again = manager.wait({"run_id": run["run_id"], "timeout_seconds": 3})
            self.assertEqual(again["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 2)

    def test_permissions_never_marks_a_prompt_it_did_not_list(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)

            # The request already says it is blocked, but the prompt is not in
            # the permission list yet. Nothing was shown, so nothing is marked.
            run = manager.spawn({"task": "prompt not listed yet", "cwd": root})
            with daemon.lock:
                request = daemon.requests[run["turn_id"]]
                request["state"] = "waiting_for_permission"
                request["permission_id"] = "not-listed-yet"
            listed = manager.permissions({"run_id": run["run_id"]})
            self.assertEqual(listed["permissions"], [])
            started = time.monotonic()
            result = manager.wait({"run_id": run["run_id"], "timeout_seconds": 3})
            self.assertEqual(result["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 2)

            # A prompt raised between the status read and the list read is in
            # the response, and the next wait still reports it.
            other = manager.spawn({"task": "prompt raised mid-call", "cwd": root})
            raised = []

            def raise_after_first_read(real):
                def read(*args, **kwargs):
                    result = real(*args, **kwargs)
                    if not raised:
                        raised.append(daemon.add_permission(other["turn_id"], "write"))
                    return result

                return read

            with mock.patch.object(
                manager.client,
                "request_status",
                side_effect=raise_after_first_read(manager.client.request_status),
            ), mock.patch.object(
                manager.client,
                "pending_permissions",
                side_effect=raise_after_first_read(manager.client.pending_permissions),
            ):
                listed = manager.permissions({"run_id": other["run_id"]})
            self.assertEqual(
                [item["permission_id"] for item in listed["permissions"]], raised
            )
            started = time.monotonic()
            result = manager.wait({"run_id": other["run_id"], "timeout_seconds": 3})
            self.assertEqual(result["status"], "waiting_for_permission")
            self.assertLess(time.monotonic() - started, 2)

    def test_concurrency_is_bounded(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            for number in range(module.MAX_ACTIVE):
                manager.spawn({"task": f"task {number}", "cwd": root})
            with self.assertRaisesRegex(module.PluginError, "concurrency limit"):
                manager.spawn({"task": "one too many", "cwd": root})

    def test_runs_the_daemon_forgot_release_their_slots(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            runs = [
                manager.spawn({"task": f"task {number}", "cwd": root})
                for number in range(module.MAX_ACTIVE)
            ]
            daemon.say(runs[0]["turn_id"], "partial findings")
            daemon.forget_requests()

            # Before the fix all four stayed active forever and this raised
            # "subagent concurrency limit reached (4)" for every session.
            replacement = manager.spawn({"task": "after restart", "cwd": root})
            self.assertEqual(replacement["status"], "running")
            lost = [manager.refresh(run["run_id"]) for run in runs]
            self.assertEqual({run["status"] for run in lost}, {"lost"})
            self.assertEqual(lost[0]["output"], "partial findings")
            self.assertIsNone(lost[1]["output"])
            self.assertIn("no longer tracks this turn", lost[0]["error"])
            self.assertIsNotNone(lost[0]["finished_at"])

            # A lost run can be continued in its durable child session.
            followed = manager.send({"run_id": runs[0]["run_id"], "message": "continue"})
            self.assertEqual(followed["status"], "running")
            self.assertEqual(followed["session_id"], runs[0]["session_id"])

    def test_a_request_missing_moments_after_spawn_is_not_declared_lost(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "fresh", "cwd": root})
            daemon.forget_requests()
            with mock.patch.object(module, "LOST_GRACE_SECONDS", 60):
                self.assertEqual(manager.refresh(run["run_id"])["status"], "running")

    def test_cancel_of_an_unknown_request_settles_instead_of_cancelling_forever(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "orphan", "cwd": root})
            daemon.forget_requests()
            # The daemon's explicit "request not found" is authoritative, so the
            # grace period does not apply.
            with mock.patch.object(module, "LOST_GRACE_SECONDS", 60):
                result = manager.cancel({"run_id": run["run_id"]})
            self.assertEqual(result["status"], "lost")
            self.assertEqual(manager.list_runs({"active_only": True})["runs"], [])

    def test_cancel_of_a_finished_request_reports_how_it_finished(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "race", "cwd": root})
            daemon.complete(run["turn_id"], "finished first")
            result = manager.cancel({"run_id": run["run_id"]})
            self.assertEqual(result["status"], "completed")
            self.assertEqual(result["output"], "finished first")

    def test_a_malformed_cancel_acknowledgement_changes_nothing(self):
        # Only the daemon's own acknowledgement (`ok` exactly true, the same
        # request id, state cancelling) means a cancellation is in flight.
        # Anything else is neither acceptance nor refusal: an error, no write.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            accepted = {"ok": True, "request_id": run["turn_id"], "state": "cancelling"}
            responses = [
                {},
                dict(accepted, ok=1),
                dict(accepted, ok="true"),
                {"ok": True, "state": "cancelling"},
                dict(accepted, request_id="another-request"),
                {"ok": True, "request_id": run["turn_id"]},
                dict(accepted, state="running"),
                dict(accepted, state="completed"),
                dict(accepted, state="cancelled"),
                [],
                b"not JSON: private daemon details",
            ]
            before = manager.store.path.read_bytes()
            for response in responses:
                with self.subTest(response=response):
                    daemon.cancel_reply = (200, response)
                    with self.assertRaises(module.PluginError) as raised:
                        manager.cancel({"run_id": run["run_id"]})
                    self.assertNotIn("private daemon details", str(raised.exception))
                    self.assertEqual(manager.store.path.read_bytes(), before)
                    self.assertEqual(manager.store.get(run["run_id"])["status"], "running")
                    self.assertEqual(daemon.requests[run["turn_id"]]["state"], "running")
            self.assertEqual(len(daemon.cancel_calls), len(responses))

            # The daemon's real acknowledgement still works afterwards.
            daemon.cancel_reply = None
            self.assertEqual(manager.cancel({"run_id": run["run_id"]})["status"], "cancelling")
            self.assertEqual(daemon.requests[run["turn_id"]]["state"], "cancelling")

    def test_a_failed_cancel_call_never_exposes_the_daemon_response_body(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            manager.watchdog_attempts = 1
            run = self.unwatched_run(manager, root)
            daemon.cancel_reply = (503, {"error": "private daemon details"})
            with self.assertRaises(module.PluginError) as raised:
                manager.cancel({"run_id": run["run_id"]})
            self.assertEqual(str(raised.exception), "Ocean daemon cancellation request failed")
            self.assertEqual(manager.store.get(run["run_id"])["status"], "running")

            # The watchdog stores the same controlled reason, not the body.
            expired = self.expire_watchdog(manager, run)
            self.assertEqual(expired["status"], "running")
            self.assertEqual(expired["error"], "Ocean daemon cancellation request failed")

            responses = self.wire_responses(root, daemon, [self.rpc(1, "cancel", run_id=run["run_id"])])
            self.assertEqual(responses[0]["error"]["code"], -32602)
            self.assertNotIn("private daemon details", responses[0]["error"]["message"])
            self.assertEqual(self.stored(root, run["run_id"])["status"], "running")

    def test_cancel_refusal_reconciliation_never_exposes_daemon_response_bodies(self):
        # Fail either the first registry lookup or refresh's subsequent lookup.
        for fail_on in (1, 2):
            with self.subTest(fail_on=fail_on), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                manager.watchdog_attempts = 1
                run = self.unwatched_run(manager, root)
                daemon.cancel_reply = (200, {"ok": False})

                def after_refusal(_request_id):
                    reads = 0

                    def fail_registry_read(_requests):
                        nonlocal reads
                        reads += 1
                        if reads == fail_on:
                            daemon.requests_reply = (503, {"error": "private reconciliation details"})

                    daemon.before_requests_reply = fail_registry_read
                    daemon.requests_reply = None

                daemon.before_cancel_reply = after_refusal
                before = manager.store.path.read_bytes()
                with mock.patch.object(manager, "_start_watchdog"), self.assertRaises(module.PluginError) as raised:
                    manager.cancel({"run_id": run["run_id"]})
                self.assertEqual(str(raised.exception), "Ocean daemon cancellation reconciliation failed")
                self.assertEqual(manager.store.path.read_bytes(), before)

                # Let the watchdog's pre-cancel refresh succeed, then fail the
                # refusal reconciliation; the durable error stays sanitized.
                daemon.before_requests_reply = None
                daemon.requests_reply = None
                expired = self.expire_watchdog(manager, run)
                self.assertEqual(expired["status"], "running")
                self.assertEqual(expired["error"], "Ocean daemon cancellation reconciliation failed")
                # Avoid a fresh process arming an already-expired watchdog.
                manager.store.update(run["run_id"], started_at=module.now_iso())
                responses = self.wire_responses(root, daemon, [self.rpc(1, "cancel", run_id=run["run_id"])])
                self.assertEqual(responses[0]["error"]["message"], "Ocean daemon cancellation reconciliation failed")
                self.assertNotIn("private reconciliation details", json.dumps(responses))
                self.assertNotIn("private reconciliation details", manager.store.path.read_text())

    def test_the_watchdog_never_claims_a_cancellation_the_daemon_did_not_accept(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            manager.watchdog_attempts = 1

            # The child finishes between the watchdog's refresh and its
            # cancel: the daemon refuses, and the run settles as it finished.
            finished = self.unwatched_run(manager, root, "finishes first")
            daemon.before_cancel = lambda request_id: daemon.complete(request_id, "beat the clock")
            settled = self.expire_watchdog(manager, finished)
            daemon.before_cancel = None
            self.assertEqual(settled["status"], "completed")
            self.assertEqual(settled["output"], "beat the clock")
            self.assertIsNone(settled["error"])
            self.assertEqual(daemon.cancel_calls, [finished["turn_id"]])

            # A malformed acknowledgement is recorded as the error it is; the
            # run stays running rather than cancelling.
            run = self.unwatched_run(manager, root, "answered badly")
            daemon.cancel_reply = (200, {"ok": True, "state": "running"})
            expired = self.expire_watchdog(manager, run)
            self.assertEqual(expired["status"], "running")
            self.assertIn("invalid cancellation acknowledgement", expired["error"])
            self.assertEqual(daemon.cancel_calls, [finished["turn_id"], run["turn_id"]])

            # Once the daemon answers properly, a poll re-arms the ceiling and
            # the cancellation goes through.
            daemon.cancel_reply = None
            manager.refresh(run["run_id"])
            self.assertTrue(
                wait_until(lambda: manager.store.get(run["run_id"])["status"] == "cancelling")
            )
            self.assertIn("elapsed-time ceiling", manager.store.get(run["run_id"])["error"])

    def test_a_poll_that_read_before_a_cancellation_does_not_undo_it(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            read = module.DaemonClient.request_status

            def read_then_cancel(client, request_id):
                request = read(client, request_id)
                manager.cancel({"run_id": run["run_id"]})
                return request

            with mock.patch.object(manager, "_start_watchdog"), mock.patch.object(
                module.DaemonClient, "request_status", read_then_cancel
            ):
                self.assertEqual(manager.refresh(run["run_id"])["status"], "cancelling")
            self.assertEqual(manager.store.get(run["run_id"])["status"], "cancelling")

    def test_cancel_acknowledgement_over_real_stdio(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)

            daemon.cancel_reply = (200, {"ok": True, "state": "cancelling"})
            responses = self.wire_responses(root, daemon, [self.rpc(1, "cancel", run_id=run["run_id"])])
            self.assertEqual(responses[0]["error"]["code"], -32602)
            self.assertIn("invalid cancellation acknowledgement", responses[0]["error"]["message"])
            self.assertEqual(self.stored(root, run["run_id"])["status"], "running")

            daemon.cancel_reply = None
            responses = self.wire_responses(root, daemon, [self.rpc(2, "cancel", run_id=run["run_id"])])
            self.assertEqual(responses[0]["result"]["status"], "cancelling")
            self.assertEqual(self.stored(root, run["run_id"])["status"], "cancelling")
            daemon.finish_cancel(run["turn_id"])
            responses = self.wire_responses(root, daemon, [self.rpc(3, "status", run_id=run["run_id"])])
            self.assertEqual(responses[0]["result"]["status"], "cancelled")

            # A cancel the daemon refuses because the turn already finished
            # reports how it finished instead of an error.
            other = self.unwatched_run(manager, root, "finished before cancel")
            daemon.complete(other["turn_id"], "wire completion")
            responses = self.wire_responses(root, daemon, [self.rpc(4, "cancel", run_id=other["run_id"])])
            self.assertEqual(responses[0]["result"]["status"], "completed")
            self.assertEqual(responses[0]["result"]["output"], "wire completion")
            self.assertEqual(daemon.cancel_calls, [run["turn_id"], run["turn_id"], other["turn_id"]])

    def test_spawn_refuses_when_the_worker_profile_would_not_narrow_tools(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            cases = [
                (None, "does not resolve"),
                ({"config": {"tools": []}, "tools": []}, "empty tool allowlist"),
                (
                    {"config": {"tools": ["read", "plugin__ocean-subagents__spawn"]}, "tools": []},
                    "allows subagent tools",
                ),
                # Names are exact.
                ({"config": {"tools": ["Read", "Bash"]}, "tools": []}, "names no built-in tool"),
                ({"config": {"tools": ["lsp"]}, "tools": ["README"]}, "names no built-in tool"),
                # Subprocess capability tools are added after narrowing.
                (
                    {
                        "config": {
                            "tools": ["read"],
                            "subprocess_capability": [{"command": "./tools/x"}],
                        },
                        "tools": [],
                    },
                    "binds subprocess capabilities",
                ),
            ]
            for worker, expected in cases:
                daemon.worker = worker
                with self.assertRaisesRegex(module.PluginError, expected):
                    manager.spawn({"task": "must not start", "cwd": root})
            self.assertEqual(daemon.payloads, [])

            # Allowlist entries from the agent's tools/ folder count too.
            daemon.worker = {"config": {"tools": []}, "tools": ["read"]}
            run = manager.spawn({"task": "ok", "cwd": root})
            self.assertEqual(run["status"], "running")

            # `send` starts a child turn as well, so it is guarded the same way.
            daemon.complete(run["turn_id"])
            manager.refresh(run["run_id"])
            daemon.worker = None
            with self.assertRaisesRegex(module.PluginError, "does not resolve"):
                manager.send({"run_id": run["run_id"], "message": "must not start"})
            self.assertEqual(len(daemon.payloads), 1)

    def test_unroutable_model_failure_lists_what_the_daemon_can_route(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "typo", "cwd": root, "model": "gpt-5.6-mini"})
            daemon.fail(run["turn_id"], "failed to resolve model `gpt-5.6-mini`: unknown model")
            result = manager.refresh(run["run_id"])
            self.assertEqual(result["status"], "failed")
            self.assertIn("failed to resolve model `gpt-5.6-mini`", result["error"])
            # `send` would reuse the bad model, so the hint points at a new spawn.
            self.assertIn("Spawn again without `model`", result["error"])
            self.assertIn("ready catalog id: deepseek-v4-pro, gpt-5.5.", result["error"])
            self.assertNotIn("glm-5.3", result["error"])

            other = manager.spawn({"task": "other failure", "cwd": root})
            daemon.fail(other["turn_id"], "provider error: 529 overloaded")
            self.assertEqual(
                manager.refresh(other["run_id"])["error"], "provider error: 529 overloaded"
            )

    def test_polling_an_unchanged_run_does_not_rewrite_state(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "slow", "cwd": root})
            with mock.patch.object(
                manager.store, "_write_locked", wraps=manager.store._write_locked
            ) as write:
                manager.wait({"run_id": run["run_id"], "timeout_seconds": 0.6})
                self.assertEqual(write.call_count, 0)
                daemon.complete(run["turn_id"], "done")
                manager.refresh(run["run_id"])
                self.assertEqual(write.call_count, 1)
                # A finished run is settled: no daemon calls, no writes.
                daemon.unavailable = True
                self.assertEqual(manager.refresh(run["run_id"])["output"], "done")
                self.assertEqual(write.call_count, 1)

    def test_finished_runs_are_pruned_but_active_runs_never_are(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            with mock.patch.object(module, "MAX_RETAINED_RUNS", 2):
                # Finish times deliberately out of insertion order: the two
                # most recently FINISHED runs survive, not the last two added.
                finish_times = [
                    "2026-07-29T12:00:03Z",
                    "2026-07-29T12:00:01Z",
                    "2026-07-29T12:00:04Z",
                    "2026-07-29T12:00:02Z",
                ]
                finished = []
                for number, finished_at in enumerate(finish_times):
                    run = manager.spawn({"task": f"done {number}", "cwd": root})
                    daemon.complete(run["turn_id"], f"output {number}", finished_at)
                    manager.refresh(run["run_id"])
                    finished.append(run["run_id"])
                active = manager.spawn({"task": "still running", "cwd": root})
            kept = set(json.loads((Path(root) / "state/runs.json").read_text())["runs"])
            self.assertEqual(kept, {finished[0], finished[2], active["run_id"]})

    def test_state_read_for_an_older_turn_cannot_overwrite_the_next_turn(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "first", "cwd": root})
            stale = manager.store.get(run["run_id"])
            daemon.complete(run["turn_id"])
            manager.refresh(run["run_id"])
            followed = manager.send({"run_id": run["run_id"], "message": "second"})

            # A watchdog that examined the first turn settles it only now.
            daemon.forget_requests()
            manager._settle_untracked(stale)
            current = manager.store.get(run["run_id"])
            self.assertEqual(current["status"], "running")
            self.assertEqual(current["request_id"], followed["turn_id"])

    def test_lost_output_is_never_an_earlier_turns_answer(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "first", "cwd": root})
            daemon.complete(run["turn_id"], "ANSWER TO FIRST TASK")
            manager.refresh(run["run_id"])
            manager.send({"run_id": run["run_id"], "message": "second"})

            # The daemon restarts before the second turn writes anything.
            daemon.forget_requests()
            lost = manager.refresh(run["run_id"])
            self.assertEqual(lost["status"], "lost")
            self.assertIsNone(lost["output"])

    def test_a_run_settled_while_its_session_was_unreadable_collects_output_later(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)

            lost = manager.spawn({"task": "lost", "cwd": root})
            daemon.say(lost["turn_id"], "partial findings")
            done = manager.spawn({"task": "done", "cwd": root})
            daemon.complete(done["turn_id"], "finished answer")
            daemon.requests.pop(lost["turn_id"])
            daemon.sessions_unreadable = True

            # Both settle at once and release their slots even though neither
            # session can be read. The completed one used to stay active.
            self.assertEqual(manager.refresh(lost["run_id"])["status"], "lost")
            settled = manager.refresh(done["run_id"])
            self.assertEqual(settled["status"], "completed")
            self.assertIsNone(settled["output"])
            self.assertEqual(manager.list_runs({"active_only": True})["runs"], [])

            daemon.sessions_unreadable = False
            self.assertEqual(manager.refresh(lost["run_id"])["output"], "partial findings")
            self.assertEqual(manager.refresh(done["run_id"])["output"], "finished answer")

    def test_a_malformed_request_list_never_settles_runs_as_lost(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "alive", "cwd": root})
            daemon.requests_malformed = True
            with self.assertRaisesRegex(module.PluginError, "no request list"):
                manager.refresh(run["run_id"])
            self.assertEqual(manager.store.get(run["run_id"])["status"], "running")

    def test_a_request_the_session_still_claims_is_not_declared_lost(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = manager.spawn({"task": "still claimed", "cwd": root})
            daemon.requests.pop(run["turn_id"])
            daemon.session_claims_active[run["session_id"]] = [run["turn_id"]]
            self.assertEqual(manager.refresh(run["run_id"])["status"], "running")
            daemon.session_claims_active.clear()
            self.assertEqual(manager.refresh(run["run_id"])["status"], "lost")

    def test_a_late_completion_read_by_the_watchdog_leaves_a_follow_up_alone(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            daemon.complete(run["turn_id"], "old turn result")
            barrier = ReplyBarrier()
            daemon.before_session_reply = barrier
            (followed, snapshot, encoded), observed = self.observe_while_replaced(
                lambda: self.expire_watchdog(manager, run),
                barrier,
                lambda: self.follow_up_snapshot(manager, run),
            )
            self.assertEqual(manager.store.get(run["run_id"]), snapshot)
            self.assertEqual(manager.store.path.read_bytes(), encoded)
            self.assertEqual(observed, snapshot)
            self.assertEqual(snapshot["request_id"], followed["turn_id"])
            self.assertEqual(snapshot["status"], "running")
            self.assertEqual(daemon.cancel_calls, [])

            # The follow-up is still the run's turn for cancel and restart.
            self.assertEqual(manager.cancel({"run_id": run["run_id"]})["status"], "cancelling")
            self.assertEqual(daemon.cancel_calls, [followed["turn_id"]])
            self.assertEqual(len(daemon.payloads), 2)

    def test_a_late_request_read_returns_the_follow_up_untouched(self):
        for state in ("errored", "cancelled"):
            with self.subTest(state=state), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                run = self.unwatched_run(manager, root)
                with daemon.lock:
                    daemon.requests[run["turn_id"]].update(
                        state=state, message="old request outcome", finished_at="2026-07-29T12:00:00Z"
                    )
                barrier = ReplyBarrier()
                daemon.before_requests_reply = barrier
                (followed, snapshot, encoded), observed = self.observe_while_replaced(
                    lambda: manager.refresh(run["run_id"]),
                    barrier,
                    lambda: self.follow_up_snapshot(manager, run),
                )
                self.assertEqual(manager.store.get(run["run_id"]), snapshot)
                self.assertEqual(manager.store.path.read_bytes(), encoded)
                self.assertEqual(observed, manager._public(snapshot))
                self.assertEqual(observed["turn_id"], followed["turn_id"])
                self.assertEqual(observed["status"], "running")
                self.assertIsNone(observed["error"])
                self.assertEqual(len(daemon.payloads), 2)

    def test_a_late_cancel_acknowledgement_never_marks_a_follow_up_cancelling(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            barrier = ReplyBarrier()
            daemon.before_cancel_reply = barrier

            def publish():
                daemon.finish_cancel(run["turn_id"])
                return self.follow_up_snapshot(manager, run)

            (followed, snapshot, encoded), observed = self.observe_while_replaced(
                lambda: manager.cancel({"run_id": run["run_id"]}), barrier, publish
            )
            self.assertEqual(manager.store.get(run["run_id"]), snapshot)
            self.assertEqual(manager.store.path.read_bytes(), encoded)
            self.assertEqual(observed, manager._public(snapshot))
            self.assertEqual(observed["status"], "running")
            self.assertEqual(manager.cancel({"run_id": run["run_id"]})["status"], "cancelling")
            self.assertEqual(daemon.cancel_calls, [run["turn_id"], followed["turn_id"]])

    def test_a_late_watchdog_acknowledgement_never_marks_a_follow_up_cancelling(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            barrier = ReplyBarrier()
            daemon.before_cancel_reply = barrier

            def publish():
                daemon.finish_cancel(run["turn_id"])
                return self.follow_up_snapshot(manager, run)

            (followed, snapshot, encoded), observed = self.observe_while_replaced(
                lambda: self.expire_watchdog(manager, run), barrier, publish
            )
            self.assertEqual(manager.store.get(run["run_id"]), snapshot)
            self.assertEqual(manager.store.path.read_bytes(), encoded)
            self.assertEqual(observed, snapshot)
            self.assertIsNone(snapshot["error"])
            self.assertEqual(daemon.cancel_calls, [run["turn_id"]])
            self.assertEqual(daemon.requests[followed["turn_id"]]["state"], "running")

    def test_an_old_watchdog_never_cancels_the_turn_that_replaced_its_own(self):
        # The watchdog checks its request before refreshing. If a follow-up
        # lands in between, that refresh reads the new turn (a fenced, correct
        # read), and the cancel is still refused because the request changed.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            run = self.unwatched_run(manager, root)
            barrier = ReplyBarrier()
            refresh = manager.refresh

            def held_refresh(*args, **kwargs):
                barrier()
                return refresh(*args, **kwargs)

            def publish():
                daemon.complete(run["turn_id"])
                return self.follow_up_snapshot(manager, run)

            with mock.patch.object(manager, "refresh", side_effect=held_refresh):
                (followed, snapshot, encoded), observed = self.observe_while_replaced(
                    lambda: self.expire_watchdog(manager, run), barrier, publish
                )
            self.assertEqual(manager.store.get(run["run_id"]), snapshot)
            self.assertEqual(manager.store.path.read_bytes(), encoded)
            self.assertEqual(observed, snapshot)
            self.assertEqual(daemon.cancel_calls, [])
            self.assertEqual(daemon.requests[followed["turn_id"]]["state"], "running")
            self.assertEqual(len(daemon.payloads), 2)

    def test_send_respects_the_concurrency_cap(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            finished = manager.spawn({"task": "finished", "cwd": root})
            daemon.complete(finished["turn_id"])
            manager.refresh(finished["run_id"])
            for number in range(module.MAX_ACTIVE):
                manager.spawn({"task": f"task {number}", "cwd": root})
            with self.assertRaisesRegex(module.PluginError, "concurrency limit"):
                manager.send({"run_id": finished["run_id"], "message": "a fifth child"})

    def test_a_refused_follow_up_starts_no_turn_and_leaves_its_run_unchanged(self):
        for observation in ("states", "unreadable"):
            with self.subTest(observation=observation), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                completed = self.completed_run(manager, root, daemon)
                active = [self.unwatched_run(manager, root) for _ in range(module.MAX_ACTIVE)]
                if observation == "states":
                    # Every active state holds its slot.
                    with daemon.lock:
                        for run, state in zip(
                            active, ("queued", "running", "waiting_for_permission", "cancelling")
                        ):
                            daemon.requests[run["turn_id"]]["state"] = state
                else:
                    # A request list that cannot be read proves nothing finished.
                    daemon.requests_malformed = True
                for operation in (
                    lambda: manager.send({"run_id": completed["run_id"], "message": "refused"}),
                    lambda: manager.spawn({"task": "refused", "cwd": root}),
                ):
                    with self.assertRaisesRegex(module.PluginError, "concurrency limit"):
                        operation()
                self.assertEqual(manager.store.get(completed["run_id"]), completed)
                self.assertEqual(len(daemon.payloads), 1 + module.MAX_ACTIVE)
                self.assertTrue(
                    all(manager.store.get(run["run_id"])["status"] in module.ACTIVE_STATES for run in active)
                )

    def test_concurrent_spawn_and_send_cannot_both_take_the_last_slot(self):
        for first_kind in ("spawn", "send"):
            with self.subTest(first=first_kind), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                completed = self.completed_run(manager, root, daemon)
                for _ in range(module.MAX_ACTIVE - 1):
                    self.unwatched_run(manager, root)
                spawn = lambda: manager.spawn({"task": "contending spawn", "cwd": root})
                send = lambda: manager.send({"run_id": completed["run_id"], "message": "contending send"})
                first, second = (spawn, send) if first_kind == "spawn" else (send, spawn)
                with mock.patch.object(manager, "_start_watchdog"):
                    results = self.overlapping_admissions(daemon, first, second)
                self.assertEqual(sum(isinstance(result, dict) for result in results), 1)
                errors = [result for result in results if isinstance(result, module.PluginError)]
                self.assertEqual(len(errors), 1)
                self.assertIn("concurrency limit", str(errors[0]))
                self.assertEqual(len(daemon.payloads), module.MAX_ACTIVE + 1)
                active = [run for run in manager.store.all() if run["status"] in module.ACTIVE_STATES]
                self.assertEqual(len(active), module.MAX_ACTIVE)
                if first_kind == "spawn":
                    self.assertEqual(manager.store.get(completed["run_id"]), completed)

    def test_concurrent_sends_start_one_follow_up_for_a_run(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            completed = self.completed_run(manager, root, daemon)
            send = lambda: manager.send({"run_id": completed["run_id"], "message": "one follow-up"})
            with mock.patch.object(manager, "_start_watchdog") as watchdog:
                results = self.overlapping_admissions(daemon, send, send)
            accepted = [result for result in results if isinstance(result, dict)]
            errors = [result for result in results if isinstance(result, module.PluginError)]
            self.assertEqual(len(accepted), 1)
            self.assertEqual(len(errors), 1)
            self.assertIn("active turn", str(errors[0]))
            current = manager.store.get(completed["run_id"])
            self.assertEqual(current["request_id"], accepted[0]["turn_id"])
            self.assertEqual(len(current["turns"]), 2)
            self.assertEqual(len(daemon.payloads), 2)
            # The refused send's refresh re-arms the (idempotent) watchdog for
            # the turn the first one started; nothing else is armed.
            self.assertEqual({call.args for call in watchdog.call_args_list}, {(completed["run_id"],)})

    def test_lifecycle_reads_do_not_wait_for_an_admission_in_flight(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            manager = self.manager(root, daemon)
            completed = self.completed_run(manager, root, daemon)
            barrier = ReplyBarrier()
            daemon.before_turn_reply = barrier

            def observe_predecessor():
                # Held POST: the store and refresh stay usable meanwhile, and
                # the run still names its predecessor until publication.
                self.assertEqual(manager.store.get(completed["run_id"]), completed)
                return manager.refresh(completed["run_id"])

            with mock.patch.object(manager, "_start_watchdog") as watchdog:
                observed, followed = self.observe_while_replaced(
                    lambda: manager.send({"run_id": completed["run_id"], "message": "during a refresh"}),
                    barrier,
                    observe_predecessor,
                )
            self.assertEqual(observed["status"], "completed")
            current = manager.store.get(completed["run_id"])
            self.assertEqual(followed["status"], "running")
            self.assertEqual(current["request_id"], followed["turn_id"])
            self.assertNotEqual(current["decision_token"], completed["decision_token"])
            self.assertEqual(current["decision_token"], daemon.payloads[-1]["decision_token"])
            self.assertEqual(current["turns"][:-1], completed["turns"])
            watchdog.assert_called_once_with(completed["run_id"])

    def test_a_refused_or_unreadable_turn_reply_is_never_replayed_or_published(self):
        for reply in ({"ok": False, "error": "synthetic refusal"}, {"ok": True}, b"lost acknowledgement"):
            with self.subTest(reply=reply), tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
                manager = self.manager(root, daemon)
                completed = self.completed_run(manager, root, daemon)
                daemon.turn_reply = (202, reply)
                with mock.patch.object(manager, "_start_watchdog") as watchdog:
                    with self.assertRaises(module.PluginError):
                        manager.send({"run_id": completed["run_id"], "message": "one explicit attempt"})
                # Run publication is unchanged, but the unknown attempt must
                # now be durable even for a follow-up.
                self.assertEqual(manager.store.get(completed["run_id"]), completed)
                self.assertEqual(len(manager.store.dispatches("unresolved")), 1)
                self.assertEqual(len(daemon.payloads), 2)
                watchdog.assert_not_called()
                daemon.turn_reply = None
                manager.refresh(completed["run_id"])
                manager.wait({"run_id": completed["run_id"], "timeout_seconds": 0})
                manager.list_runs({})
                self.assertEqual(len(daemon.payloads), 2)
                self.assertEqual(manager.store.get(completed["run_id"]), completed)
                restarted = self.manager(root, daemon)
                with self.assertRaisesRegex(module.PluginError, "held as unknown"):
                    restarted.send({"run_id": completed["run_id"], "message": "no replay"})
                self.assertEqual(len(daemon.payloads), 2)

    def overdue_run(self, root, request_id, session_id):
        state = Path(root) / "state"
        state.mkdir(mode=0o700)
        run_id = str(uuid.uuid4())
        long_ago = "2026-07-29T12:00:00+00:00"
        run = {
            "run_id": run_id,
            "task": "overdue",
            "role": "general worker",
            "cwd": root,
            "model": None,
            "status": "running",
            "turn_id": request_id,
            "request_id": request_id,
            "session_id": session_id,
            "output": None,
            "error": None,
            "created_at": long_ago,
            "updated_at": long_ago,
            "started_at": long_ago,
            "finished_at": None,
            "timeout_seconds": 30,
            "decision_token": "token",
            "turns": [],
        }
        (state / "runs.json").write_text(
            json.dumps({"schema_version": module.SCHEMA_VERSION, "runs": {run_id: run}, "dispatches": {}})
        )
        return run_id

    def test_startup_watchdog_retries_until_the_daemon_answers(self):
        # The daemon launches plugins before its listener binds, so the first
        # watchdog call for an overdue run fails. It used to give up for good.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            run_id = self.overdue_run(root, str(uuid.uuid4()), str(uuid.uuid4()))
            daemon.unavailable = True
            # Enough attempts that the retry window cannot close before the
            # test brings the daemon back, however loaded the machine is.
            with mock.patch.object(module, "WATCHDOG_RETRY_SECONDS", 0.05), mock.patch.object(
                module, "WATCHDOG_ATTEMPTS", 2_000
            ):
                manager = self.manager(root, daemon)
                self.assertTrue(
                    wait_until(lambda: manager.store.get(run_id)["error"] is not None)
                )
                self.assertEqual(manager.store.get(run_id)["status"], "running")
                daemon.unavailable = False
                self.assertTrue(
                    wait_until(lambda: manager.store.get(run_id)["status"] == "lost")
                )

    def test_watchdog_cancels_an_overdue_turn_that_is_still_running(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            request_id, session_id = str(uuid.uuid4()), str(uuid.uuid4())
            daemon.requests[request_id] = {
                "request_id": request_id,
                "session_id": session_id,
                "state": "running",
                "message": "agent turn running",
            }
            daemon.sessions[session_id] = []
            run_id = self.overdue_run(root, request_id, session_id)
            manager = self.manager(root, daemon)
            self.assertTrue(
                wait_until(lambda: manager.store.get(run_id)["status"] == "cancelling")
            )
            self.assertEqual(daemon.cancel_calls, [request_id])
            self.assertIn("elapsed-time ceiling", manager.store.get(run_id)["error"])

            # Polling a run that is already cancelling neither asks again nor
            # starts another watchdog thread per poll.
            self.assertTrue(wait_until(lambda: not manager.watchdogs))
            real_thread, started = threading.Thread, []

            def recording_thread(*args, **kwargs):
                started.append(kwargs.get("name"))
                return real_thread(*args, **kwargs)

            with mock.patch.object(module.threading, "Thread", side_effect=recording_thread):
                for _ in range(3):
                    manager.refresh(run_id)
            self.assertEqual([name for name in started if name], [])
            self.assertEqual(daemon.cancel_calls, [request_id])

            # If the daemon then forgets the request, the reason for the
            # cancellation survives beside the lost explanation.
            daemon.forget_requests()
            lost = manager.refresh(run_id)
            self.assertEqual(lost["status"], "lost")
            self.assertIn("no longer tracks this turn", lost["error"])
            self.assertIn("elapsed-time ceiling", lost["error"])

    def test_a_cancelling_run_persisted_across_a_restart_settles_on_its_own(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            run_id = self.overdue_run(root, str(uuid.uuid4()), str(uuid.uuid4()))
            state = Path(root) / "state/runs.json"
            data = json.loads(state.read_text())
            data["runs"][run_id]["status"] = "cancelling"
            state.write_text(json.dumps(data))
            # The daemon restarted and no longer knows the request. Nobody has
            # to call a tool for the startup watchdog to notice.
            manager = self.manager(root, daemon)
            self.assertTrue(wait_until(lambda: manager.store.get(run_id)["status"] == "lost"))
            self.assertEqual(daemon.cancel_calls, [])

    def test_the_ceiling_reason_survives_a_restart_that_starts_unreachable(self):
        # The daemon launches plugins before its listener binds, so the
        # startup watchdog's first call always fails. That failure must not
        # replace the reason the run was being cancelled.
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            run_id = self.overdue_run(root, str(uuid.uuid4()), str(uuid.uuid4()))
            state = Path(root) / "state/runs.json"
            data = json.loads(state.read_text())
            data["runs"][run_id]["status"] = "cancelling"
            data["runs"][run_id]["error"] = "elapsed-time ceiling reached; cancellation requested"
            state.write_text(json.dumps(data))
            daemon.unavailable = True
            real_status, refused = module.DaemonClient.request_status, []

            def counted_status(client, request_id):
                try:
                    return real_status(client, request_id)
                except module.PluginError:
                    refused.append(request_id)
                    raise

            with mock.patch.object(module, "WATCHDOG_RETRY_SECONDS", 0.05), mock.patch.object(
                module, "WATCHDOG_ATTEMPTS", 2_000
            ), mock.patch.object(module.DaemonClient, "request_status", counted_status):
                manager = self.manager(root, daemon)
                self.assertTrue(wait_until(lambda: len(refused) >= 2))
                self.assertIn("elapsed-time ceiling", manager.store.get(run_id)["error"])
                daemon.unavailable = False
                self.assertTrue(
                    wait_until(lambda: manager.store.get(run_id)["status"] == "lost")
                )
            lost = manager.store.get(run_id)
            self.assertIn("elapsed-time ceiling", lost["error"])
            self.assertNotIn("HTTP 503", lost["error"])
            self.assertEqual(daemon.cancel_calls, [])

    def test_a_cancellation_still_in_flight_after_a_restart_is_not_asked_for_twice(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            request_id, session_id = str(uuid.uuid4()), str(uuid.uuid4())
            daemon.requests[request_id] = {
                "request_id": request_id,
                "session_id": session_id,
                "state": "cancelling",
                "message": "cancel requested; cancellation token sent",
            }
            daemon.sessions[session_id] = []
            run_id = self.overdue_run(root, request_id, session_id)
            state = Path(root) / "state/runs.json"
            data = json.loads(state.read_text())
            data["runs"][run_id]["status"] = "cancelling"
            state.write_text(json.dumps(data))
            real_status, polled = module.DaemonClient.request_status, []

            def counted_status(client, polled_id):
                polled.append(polled_id)
                return real_status(client, polled_id)

            with mock.patch.object(module.DaemonClient, "request_status", counted_status):
                manager = self.manager(root, daemon)
                self.assertTrue(wait_until(lambda: polled and not manager.watchdogs))
            self.assertEqual(manager.store.get(run_id)["status"], "cancelling")
            self.assertEqual(daemon.cancel_calls, [])

    def test_refresh_rearms_a_watchdog_that_gave_up(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            request_id, session_id = str(uuid.uuid4()), str(uuid.uuid4())
            daemon.requests[request_id] = {
                "request_id": request_id,
                "session_id": session_id,
                "state": "running",
                "message": "agent turn running",
            }
            daemon.sessions[session_id] = []
            run_id = self.overdue_run(root, request_id, session_id)
            daemon.unavailable = True
            with mock.patch.object(module, "WATCHDOG_ATTEMPTS", 1):
                manager = self.manager(root, daemon)
                self.assertTrue(wait_until(lambda: not manager.watchdogs))
            self.assertEqual(manager.store.get(run_id)["status"], "running")
            self.assertEqual(daemon.cancel_calls, [])

            # The ceiling must still be enforced once the daemon is back.
            daemon.unavailable = False
            manager.refresh(run_id)
            self.assertTrue(
                wait_until(lambda: manager.store.get(run_id)["status"] == "cancelling")
            )
            self.assertEqual(daemon.cancel_calls, [request_id])

    def test_watchdog_for_a_pruned_run_exits_quietly(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            run_id = self.overdue_run(root, str(uuid.uuid4()), str(uuid.uuid4()))
            daemon.unavailable = True
            with mock.patch.object(module, "WATCHDOG_RETRY_SECONDS", 0.05), mock.patch.object(
                module, "WATCHDOG_ATTEMPTS", 2_000
            ):
                manager = self.manager(root, daemon)
                self.assertTrue(
                    wait_until(lambda: manager.store.get(run_id)["error"] is not None)
                )
                with manager.store._txn():
                    del manager.store.data["runs"][run_id]
                    manager.store._write_locked()
                self.assertTrue(wait_until(lambda: not manager.watchdogs))

    def test_check_reads_state_without_starting_watchdogs(self):
        with tempfile.TemporaryDirectory() as root, FakeDaemon() as daemon:
            self.overdue_run(root, str(uuid.uuid4()), str(uuid.uuid4()))
            environment = {
                "OCEAN_SUBAGENT_STATE_DIR": str(Path(root) / "state"),
                "OCEAN_DAEMON_URL": daemon.url,
            }
            with mock.patch.dict(module.os.environ, environment), mock.patch.object(
                module, "build_manager", side_effect=AssertionError("check must not build")
            ), mock.patch("builtins.print"):
                self.assertEqual(module.main(["--check"]), 0)
            self.assertEqual(daemon.cancel_calls, [])


WRITER_SCRIPT = """
import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("m", sys.argv[1])
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
store = m.JsonStore(Path(sys.argv[2]))  # loaded once, then kept cached
tag = sys.argv[3]
for i in range(int(sys.argv[4])):
    run_id = f"{tag}-{i}"
    store.put({"run_id": run_id, "request_id": "r", "status": "running"})
    store.update(run_id, status="running", note=str(i))
"""


class OfflineMigrationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name)
        self.path = self.state / "runs.json"
        self.run = {
            "run_id": "run-1",
            "session_id": "stored-session",
            "request_id": "untracked-request",
            "status": "cancelling",
            "error": "elapsed-time ceiling reached; cancellation requested",
            "permission_id": "old-permission",
        }
        self.finished = {"run_id": "run-2", "status": "completed", "output": "retained"}
        self.original = json.dumps(
            {"schema_version": 1, "runs": {"run-1": self.run, "run-2": self.finished}},
            indent=2,
        ).encode()
        self.path.write_bytes(self.original)
        self.port = socket.socket()
        self.addCleanup(self.port.close)
        self.port.bind(("127.0.0.1", 0))
        self.env = dict(
            os.environ,
            OCEAN_DAEMON_URL=f"http://127.0.0.1:{self.port.getsockname()[1]}",
            OCEAN_SUBAGENT_STATE_DIR=str(self.state),
        )
        self.plugin = [sys.executable, str(ROOT / "ocean-subagents.py")]

    def migrate(self):
        return subprocess.run(
            [*self.plugin, "--migrate-legacy-state"],
            env=self.env, capture_output=True, text=True, timeout=10,
        )

    def assert_refused(self, message):
        before = sorted(self.state.iterdir())
        result = self.migrate()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)
        self.assertEqual(self.path.read_bytes(), self.original)
        self.assertEqual(sorted(self.state.iterdir()), before)

    def test_migration_preserves_legacy_runs_and_clears_active_list(self):
        result = self.migrate()
        self.assertEqual(result.returncode, 0, result.stderr)
        backups = list(self.state.glob("runs.json.schema-1.*.bak"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_bytes(), self.original)
        self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
        store = module.JsonStore(self.state)
        self.assertEqual(store.dispatches(), [])
        self.assertEqual(store.get("run-2"), self.finished)
        run = store.get("run-1")
        self.assertEqual(run["status"], "lost")
        self.assertEqual(run["request_id"], self.run["request_id"])
        self.assertEqual(run["session_id"], self.run["session_id"])
        self.assertIn(self.run["error"], run["error"])
        self.assertIsNone(run["permission_id"])
        self.assertTrue(run["finished_at"])

        reply = subprocess.run(
            self.plugin, env=self.env, capture_output=True, text=True, timeout=10, check=True,
            input=json.dumps({
                "jsonrpc": "2.0", "id": 1, "method": "invoke_tool",
                "params": {"name": "list", "args": {"active_only": True}},
            }) + "\n",
        )
        self.assertEqual(json.loads(reply.stdout)["result"], {"runs": []})
        converted = self.path.read_bytes()
        retry = self.migrate()
        self.assertEqual(retry.returncode, 0, retry.stderr)
        self.assertEqual(self.path.read_bytes(), converted)
        self.assertEqual(list(self.state.glob("*.bak")), backups)

    def test_migration_refuses_listening_daemon_port(self):
        self.port.listen()
        self.assert_refused("daemon port is listening")

    def test_migration_refuses_held_state_lock(self):
        with (self.state / "runs.json.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assert_refused("state lock is held")

    def test_migration_refuses_another_plugin_process(self):
        legacy = self.state / "ocean-subagents.py"
        legacy.write_text("import sys\nprint('ready', flush=True)\nsys.stdin.read()\n")
        with subprocess.Popen(
            [sys.executable, str(legacy)], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, text=True,
        ) as holder:
            try:
                self.assertEqual(holder.stdout.readline().strip(), "ready")
                self.assert_refused("another ocean-subagents.py process is running")
            finally:
                holder.stdin.close()
                holder.wait(timeout=5)


class SharedCustodyTests(unittest.TestCase):
    def test_two_writer_processes_never_lose_a_run(self):
        with tempfile.TemporaryDirectory() as root:
            state = Path(root) / "state"
            plugin = str(ROOT / "ocean-subagents.py")
            procs = [
                subprocess.Popen([sys.executable, "-c", WRITER_SCRIPT, plugin, str(state), tag, "40"])
                for tag in ("a", "b")
            ]
            for proc in procs:
                self.assertEqual(proc.wait(timeout=120), 0)
            runs = module.JsonStore(state).data["runs"]
            self.assertEqual(
                sorted(runs), sorted(f"{t}-{i}" for t in ("a", "b") for i in range(40))
            )

    def test_killed_lock_holder_does_not_block_next_writer(self):
        with tempfile.TemporaryDirectory() as root:
            state = Path(root) / "state"
            plugin = str(ROOT / "ocean-subagents.py")
            holder = subprocess.Popen(
                [
                    sys.executable, "-c",
                    "import importlib.util,sys,time\nfrom pathlib import Path\n"
                    "s=importlib.util.spec_from_file_location('m',sys.argv[1])\n"
                    "m=importlib.util.module_from_spec(s);s.loader.exec_module(m)\n"
                    "st=m.JsonStore(Path(sys.argv[2]))\n"
                    "with st._txn():\n print('held',flush=True);time.sleep(600)",
                    plugin, str(state),
                ],
                stdout=subprocess.PIPE, text=True,
            )
            self.assertEqual(holder.stdout.readline().strip(), "held")
            holder.kill()
            holder.wait()
            store = module.JsonStore(state)
            store.put({"run_id": "x", "request_id": "r", "status": "running"})
            self.assertIn("x", module.JsonStore(state).data["runs"])


if __name__ == "__main__":
    unittest.main()
