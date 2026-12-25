import datetime as dt
import http.server
import json
import os
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch

from tools.oceanmesh import oceanmesh


class TimeTests(unittest.TestCase):
    def test_iso_formats_explicit_utc_datetime(self):
        timestamp = dt.datetime(2024, 3, 1, 2, 3, 4, 567890, tzinfo=dt.timezone.utc)
        self.assertEqual(oceanmesh.iso(timestamp), "2024-03-01T02:03:04Z")

    def test_scan_days_crosses_utc_month_boundary(self):
        timestamp = dt.datetime(2024, 3, 1, tzinfo=dt.timezone.utc)
        with patch.object(oceanmesh, "now", return_value=timestamp):
            self.assertEqual(oceanmesh.scan_days(), ["20240301", "20240229"])


class ConfigAndTokenTests(unittest.TestCase):
    def setUp(self):
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        self.directory = Path(temp_dir.name)
        env = patch.dict(os.environ, {}, clear=True)
        env.start()
        self.addCleanup(env.stop)

    def write_config(self, **config):
        path = self.directory / "config.json"
        path.write_text(json.dumps(config), encoding="utf-8")
        return str(path)

    def test_load_config_rejects_missing_file(self):
        path = self.directory / "missing.json"
        with self.assertRaisesRegex(oceanmesh.MeshError, "no config at"):
            oceanmesh.load_config(str(path))

    def test_load_config_requires_device_and_bedrock_url(self):
        required = {"device": "test-device", "bedrock_url": "https://bedrock.invalid"}
        for key in required:
            with self.subTest(missing=key):
                path = self.write_config(**{k: v for k, v in required.items() if k != key})
                with self.assertRaisesRegex(oceanmesh.MeshError, f'missing "{key}"'):
                    oceanmesh.load_config(path)

    def test_load_config_uses_env_path_and_fills_defaults(self):
        required = {"device": "test-device", "bedrock_url": "https://bedrock.invalid"}
        path = self.write_config(**required)
        with patch.dict(os.environ, {"OCEAN_MESH_CONFIG": path}):
            self.assertEqual(
                oceanmesh.load_config(),
                dict(required, root="/shared/mesh", poll_seconds=10, seats={}, _path=path),
            )

    def test_load_config_preserves_explicit_values(self):
        config = {
            "device": "test-device",
            "bedrock_url": "https://bedrock.invalid",
            "root": "/custom/mesh",
            "poll_seconds": 3,
            "seats": {"test-seat": {"url": "http://localhost:8080"}},
        }
        path = self.write_config(**config)
        self.assertEqual(oceanmesh.load_config(path), dict(config, _path=path))

    def test_read_token_prefers_env_value_over_env_file_over_config_file(self):
        env_file = self.directory / "env-token"
        env_file.write_text(" env-file-token\n", encoding="utf-8")
        config_file = self.directory / "config-token"
        config_file.write_text(" config-file-token\n", encoding="utf-8")
        config = {"token_file": str(config_file)}

        with patch.dict(os.environ, {"OCEAN_BEDROCK_TOKEN_FILE": str(env_file)}):
            with patch.dict(os.environ, {"OCEAN_BEDROCK_TOKEN": " \tdirect-token\n"}):
                self.assertEqual(oceanmesh.read_token(config), "direct-token")
            self.assertEqual(oceanmesh.read_token(config), "env-file-token")
        self.assertEqual(oceanmesh.read_token(config), "config-file-token")

    def test_read_token_rejects_missing_sources(self):
        with self.assertRaisesRegex(oceanmesh.MeshError, "no Bedrock token"):
            oceanmesh.read_token({})


class FakeOcean:
    """Runs each message id once, like the daemon. A test says what gets lost."""

    def __init__(self, test):
        self.level = 4
        self.lose = set()        # (method, how many-th request of this kind): no answer
        self.refusal = None      # (status, error)
        self.end = {'state': 'done', 'result': {'text': 'the answer\n', 'truncated': False,
                                                'usage': {'input': 7}, 'wall_ms': 12}}
        self.transcript = []
        self.turns = {}          # message id -> request
        self.requests = []       # (method, path, body)
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def handle_one(self):
                size = int(self.headers.get('content-length') or 0)
                body = json.loads(self.rfile.read(size) or 'null')
                status, answer = fake.answer(self.command, self.path.split('?')[0], body)
                fake.requests.append((self.command, self.path, body))
                same = [r for r in fake.requests if r[0] == self.command and '/health' not in r[1]]
                if '/health' not in self.path and (self.command, len(same)) in fake.lose:
                    self.close_connection = True
                    return
                raw = json.dumps(answer).encode()
                self.send_response(status)
                self.send_header('content-length', str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_GET = do_POST = handle_one

        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.url = f'http://127.0.0.1:{server.server_port}'
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        test.addCleanup(server.server_close)
        test.addCleanup(server.shutdown)

    def answer(self, method, path, body):
        if path == '/health':
            return 200, {'ok': True, 'session_messages': self.level}
        if path == '/v1/agent/turns':
            ids = {'turn_id': body['message_id'], 'session_id': body['session_id']}
            if self.refusal:
                return self.refusal[0], {'ok': False, 'error': self.refusal[1], **ids}
            repeated = body['message_id'] in self.turns
            self.turns.setdefault(body['message_id'], body)
            return 200 if repeated else 202, {'ok': True, 'repeated': repeated, **ids}
        kind, message_id = path.split('/')[2:4]
        if kind == 'messages' and message_id in self.turns:
            message = {'ok': True, 'rev': 'r', 'reason': None, 'started_ms': 100, 'finished_ms': 200,
                       'session_id': self.turns[message_id]['session_id'], **self.end}
            return 200, message
        if kind == 'sessions':
            return 200, {'ok': True, 'session': {'transcript': self.transcript}}
        if kind == 'requests':
            return 200, {'ok': True}
        return 404, {'ok': False, 'error': 'message_not_found'}

    def posted(self):
        return [body for method, path, body in self.requests if path == '/v1/agent/turns']


LONG = [{'role': 'assistant', 'timestamp_ms': 50, 'text': 'an earlier turn'},
        {'role': 'user', 'timestamp_ms': 99, 'text': 'the request'},
        {'role': 'assistant', 'timestamp_ms': 110, 'text': 'the beginning'},
        {'role': 'tool', 'timestamp_ms': 120, 'text': 'a tool'},
        {'role': 'assistant', 'timestamp_ms': 190, 'text': 'and the end\n'},
        {'role': 'assistant', 'timestamp_ms': 300, 'text': 'a later turn'}]


class RunOnSeatTests(unittest.TestCase):
    def setUp(self):
        self.ocean = FakeOcean(self)
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        self.cwd = temp_dir.name
        pauses = patch.object(oceanmesh, "PAUSES", (0.01, 0.01))
        pauses.start()
        self.addCleanup(pauses.stop)

    def handle(self, mid="20240301-020304-abcdef", timeout=30, **msg):
        seat = {"url": self.ocean.url + "/"}
        return oceanmesh.run_on_seat(seat, {"prompt": "hello", **msg}, mid, timeout, self.cwd)

    def test_a_message_that_is_handled_twice_runs_once(self):
        self.ocean.lose = {("POST", 1), ("GET", 1)}
        first = self.handle()
        session = first["session"]
        self.assertEqual(first, {"status": "done", "stdout": "the answer\n", "session": session, "wall_ms": 12})
        self.assertEqual(self.handle(), first)
        self.assertEqual(len(self.ocean.turns), 1)
        turn, repeat, again = self.ocean.posted()
        self.assertEqual((turn, turn), (repeat, again))
        self.assertEqual((turn["session_id"], turn["cwd"]), (session, self.cwd))

        self.handle(mid="20240301-020304-fedcba", session="s-1")
        self.assertEqual(len(self.ocean.turns), 2)
        self.assertEqual(self.ocean.posted()[-1]["session_id"], "s-1")

    def test_a_long_answer_comes_from_the_session(self):
        self.ocean.end["result"].update(text="and the end\n", truncated=True)
        self.ocean.transcript = LONG
        self.assertEqual(self.handle()["stdout"], "the beginning\nand the end\n")

    def test_what_went_wrong_is_the_result(self):
        for error, changes in (
            ("too old", {"level": 2}),
            ("refused the turn: busy", {"refusal": (409, "busy")}),
            ("nobody can tell whether", {"lose": {("POST", n) for n in range(1, 4)}}),
            ("daemon_restarted", {"end": {"state": "interrupted", "reason": "daemon_restarted"}}),
        ):
            with self.subTest(error=error):
                self.ocean = FakeOcean(self)
                for name, value in changes.items():
                    setattr(self.ocean, name, value)
                result = self.handle()
                self.assertEqual(result["status"], "error")
                self.assertIn(error, result["error"])

    def test_a_turn_that_takes_too_long_is_stopped(self):
        self.ocean.end = {"state": "running"}
        self.assertIn("was stopped", self.handle(timeout=0.2)["error"])
        turn, = self.ocean.turns
        self.assertEqual(self.ocean.requests[-1][:2], ("POST", f"/v1/requests/{turn}/cancel"))
