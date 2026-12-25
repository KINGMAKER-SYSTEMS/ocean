import datetime as dt
import http.server
import json
import os
from pathlib import Path
import tempfile
import threading
import time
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
        self.up = True           # otherwise nothing gets an answer
        self.level = 4
        self.lose = set()        # (method, how many-th request of this kind): no answer
        self.refusal = None      # (status, error)
        self.end = {'state': 'done', 'result': {'text': 'the answer\n', 'truncated': False,
                                                'usage': {'input': 7}, 'wall_ms': 12}}
        self.ended = None        # how the turn ends right before it is told to stop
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
                if not fake.up:
                    self.close_connection = True
                    return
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
            if repeated and self.turns[body['message_id']] != body:
                return 409, {'ok': False, 'error': 'message_id_conflict', **ids}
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
            # A turn that has ended cannot be stopped.
            stops = self.end['state'] == 'running' and not self.ended
            self.end = {'state': 'cancelled', 'reason': 'cancelled'} if stops else self.ended or self.end
            return 200, {'ok': stops}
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
        self.ocean.lose = {("POST", 2)}
        self.assertIn("was stopped", self.handle(timeout=0.2)["error"])
        turn, = self.ocean.turns
        self.assertEqual([r[:2] for r in self.ocean.requests if "cancel" in r[1]],
                         [("POST", f"/v1/requests/{turn}/cancel")] * 2)


    def test_a_turn_that_ends_just_before_it_is_stopped_gives_its_answer(self):
        self.ocean.ended, self.ocean.end = self.ocean.end, {"state": "running"}
        result = self.handle(timeout=0.2)
        self.assertEqual((result["status"], result["stdout"]), ("done", "the answer\n"))


class FakeBedrock:
    def __init__(self):
        self.files = {}
        self.broken = None  # "before" or "after": a claim gets no answer, before or after it is saved

    def list(self, path):
        return [name[len(path) + 1:] for name in self.files if name.startswith(path + "/")]

    def get(self, path):
        return self.files.get(path)

    def put(self, path, obj, create_only=False):
        if create_only and path in self.files:
            return False
        broken, self.broken = self.broken if create_only else None, None if create_only else self.broken
        if broken != "before":
            self.files[path] = obj
        if broken:
            raise OSError("no answer")
        return True


class AgentTests(unittest.TestCase):
    def setUp(self):
        self.ocean = FakeOcean(self)
        self.bedrock = FakeBedrock()
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        self.directory = temp_dir.name
        for name, value in (("PAUSES", (0.01, 0.01)), ("Bedrock", lambda _: self.bedrock)):
            patched = patch.object(oceanmesh, name, value)
            patched.start()
            self.addCleanup(patched.stop)
        self.day = oceanmesh.scan_days()[0]
        self.mid = self.send("020304-abcdef", "hello")

    def send(self, name, prompt):
        mid = f"{self.day}-{name}"
        self.bedrock.put(f"inbox/here/{self.day}/{mid}.json",
                         {"id": mid, "to": "seat@here", "from": "somebody", "prompt": prompt})
        return mid

    def agent(self, started, cwd):
        """An agent of this device, with its own idea of where a prompt runs."""
        path = os.path.join(self.directory, cwd)
        agent = oceanmesh.Agent({"device": "here", "seats": {"seat": {"url": self.ocean.url}},
                                 "default_cwd": path, "turn_timeout_seconds": 30})
        agent.started = started
        agent.log = lambda *_: None
        return agent

    def wait(self, what):
        until = time.monotonic() + 20
        while not what():
            self.assertLess(time.monotonic(), until, "it did not happen")
            time.sleep(0.01)

    def result(self, mid=None):
        return self.bedrock.get(f"results/{self.day}/{mid or self.mid}.json")

    def prompts(self):
        return [turn["prompt"] for turn in self.ocean.turns.values()]

    def test_a_claim_without_an_answer_is_made_again(self):
        for broken in ("before", "after"):
            with self.subTest(broken=broken):
                mid = self.send(f"030000-{broken}", broken)
                agent = self.agent(broken, "a")
                agent.handled.add(self.mid)
                self.bedrock.broken = broken
                with self.assertRaises(OSError):
                    agent.poll()
                self.assertEqual(agent.busy, {})
                agent.poll()
                self.wait(lambda: (self.result(mid) or {}).get("status") == "done")
                self.assertEqual(self.prompts().count(broken), 1)

    def test_the_next_agent_gets_the_answer_of_a_turn_that_goes_on(self):
        end, self.ocean.end = self.ocean.end, {"state": "running"}
        killed = self.agent("first", "a")
        killed.finish = lambda *_: None
        killed.poll()
        self.wait(lambda: self.ocean.turns)
        self.assertEqual(self.result()["status"], "claimed")
        session = self.result()["session"]
        self.ocean.end = end

        # After a reboot the agent can be there before its seat.
        self.ocean.up = False
        following = self.send("020305-abcdef", "the next one")
        after = self.agent("second", "b")
        after.recover()
        after.take_up()
        after.poll()
        self.assertEqual((after.busy, self.result()["status"]), ({"seat": self.mid}, "claimed"))
        self.assertIsNone(self.result(following))
        self.ocean.up = True
        after.take_up()
        self.wait(lambda: not after.busy and self.result()["status"] != "claimed")
        result = self.result()
        self.assertEqual((result["status"], result["stdout"]), ("done", "the answer\n"))
        self.assertEqual(result["session"], session)
        self.assertEqual([turn["session_id"] for turn in self.ocean.turns.values()], [session])
        self.assertEqual(after.owed, [])
        after.poll()
        self.wait(lambda: not after.busy)
        self.assertEqual(self.prompts(), ["hello", "the next one"])

    def test_a_turn_whose_seat_is_away_when_the_time_is_up_goes_on_later(self):
        end, self.ocean.end = self.ocean.end, {"state": "running"}
        agent = self.agent("first", "a")
        agent.turn_timeout = 0.1
        self.ocean.lose = {("POST", n) for n in range(2, 5)}
        agent.poll()
        self.wait(lambda: agent.owed)
        self.ocean.up = False
        following = self.send("020305-abcdef", "the next one")
        agent.take_up()
        agent.poll()
        self.assertEqual(self.result()["status"], "claimed")
        self.assertIsNone(self.result(following))

        self.ocean.up, self.ocean.end = True, end
        agent.turn_timeout = 30
        agent.take_up()
        self.wait(lambda: not agent.busy and self.result()["status"] != "claimed")
        self.assertEqual((self.result()["status"], self.result()["stdout"]), ("done", "the answer\n"))
        agent.poll()
        self.wait(lambda: not agent.busy)
        self.assertEqual(self.prompts(), ["hello", "the next one"])

    def test_one_pass_does_not_wait_for_a_seat_that_is_away(self):
        self.bedrock.put(f"results/{self.day}/{self.mid}.json",
                         {"id": self.mid, "to": "seat@here", "by": "here", "agent": "older", "status": "claimed",
                          "session": "s-1"})
        self.ocean.up = False
        agent = self.agent("newer", "a")
        once = threading.Thread(target=agent.run, kwargs={"once": True}, daemon=True)
        with patch.object(oceanmesh, "tailnet_name", lambda: "here"), \
                patch.object(oceanmesh, "other_instances", dict):
            once.start()
            once.join(20)
        self.assertFalse(once.is_alive())
        self.assertEqual(self.result()["status"], "claimed")

    def test_a_turn_without_an_id_is_not_sent_again(self):
        # As an agent before 0.2.0 claimed it.
        self.bedrock.put(f"results/{self.day}/{self.mid}.json",
                         {"id": self.mid, "to": "seat@here", "by": "here", "agent": "older", "status": "claimed"})
        agent = self.agent("newer", "a")
        agent.recover()
        agent.take_up()
        agent.poll()
        self.assertEqual(self.result()["status"], "error")
        self.assertIn("cannot find its answer", self.result()["error"])
        self.assertEqual(self.ocean.posted(), [])
