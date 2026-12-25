"""Offline tests for couriers/hub/router.py, against a fake daemon and a fake Slack."""
import contextlib
import http.server
import importlib.util
import io
import json
from pathlib import Path
import threading
import unittest
from unittest import mock
import uuid

COURIERS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('router', COURIERS / 'hub/router.py')
router = importlib.util.module_from_spec(spec)
spec.loader.exec_module(router)

PLACEHOLDER = "(the agent returned no text for this turn)"


class FakeOcean:
    """Runs each message id once, like the daemon. A test says what gets lost."""

    def __init__(self, test):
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

class SessionKeyTests(unittest.TestCase):
    def test_explicit_key_wins(self):
        self.assertEqual(
            router.session_key('ship', 'C1', '1.2', explicit='custom:key'),
            'custom:key')

    def test_composed_from_courier_channel_thread(self):
        self.assertEqual(router.session_key('ship', 'C1', '1700.5'),
                         'slack:ship:C1:1700.5')

    def test_fallbacks_for_missing_channel_and_thread(self):
        self.assertEqual(router.session_key('ship', None, None),
                         'slack:ship:unknown:dm')
        self.assertEqual(router.session_key('ship', '', ''),
                         'slack:ship:unknown:dm')

    def test_empty_explicit_key_is_ignored(self):
        self.assertEqual(router.session_key('ship', 'C1', None, explicit=''),
                         'slack:ship:C1:dm')


class SessionIdTests(unittest.TestCase):
    def test_deterministic_valid_uuid(self):
        a = router.session_id_for('slack:ship:C1:dm')
        self.assertEqual(a, router.session_id_for('slack:ship:C1:dm'))
        self.assertEqual(str(uuid.UUID(a)), a)
        self.assertEqual(uuid.UUID(a).version, 5)

    def test_differs_for_different_keys(self):
        self.assertNotEqual(router.session_id_for('slack:ship:C1:dm'),
                            router.session_id_for('slack:ship:C2:dm'))


class RunTests(unittest.TestCase):
    def setUp(self):
        self.ocean = FakeOcean(self)
        for name, value in (('DAEMON_URL', self.ocean.url), ('PAUSES', (0.01, 0.01))):
            patch = mock.patch.object(router, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        self.sent = []

    def run_command(self):
        """Run an agentic command from Slack. Returns its exit code and what it prints."""
        table = {'/ask': {'courier': 'ask', 'dir': '/couriers/ask', 'mode': 'agentic',
                          'entry': '', 'command': {'prompt': 'Answer.'}}}

        def deliver(channel, thread_ts, text):
            self.sent.append((channel, thread_ts, text))
            return {'ok': True}

        out, err, code = io.StringIO(), io.StringIO(), 0
        with mock.patch.object(router, 'load_registry', return_value=table), \
                mock.patch.object(router, 'deliver_reply', deliver), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                router.cmd_run(['--channel', 'C1', '--thread-ts', '1.2', '/ask', 'why?'])
            except SystemExit as e:
                code = e.code
        return code, json.loads(out.getvalue() or err.getvalue())

    def test_a_lost_answer_does_not_run_the_command_twice(self):
        self.ocean.lose = {('POST', 1), ('GET', 1)}
        code, printed = self.run_command()
        self.assertEqual(code, 0, printed)
        self.assertEqual(self.sent, [('C1', '1.2', 'the answer')])
        self.assertEqual(printed['usage'], {'input': 7})
        first, second = self.ocean.posted()
        self.assertEqual(first, second)
        self.assertEqual(len(self.ocean.turns), 1)
        session = router.session_id_for('slack:ask:C1:1.2')
        self.assertEqual((first['session_id'], printed['session_id']), (session, session))
        self.assertEqual(first['prompt'], 'Answer.\n\nOperator args: why?')
        self.assertTrue(first['create_if_missing'])
        self.assertEqual(first['on_restart'], 'resume')

    def test_the_next_command_of_a_thread_is_a_message_of_its_own(self):
        self.run_command()
        self.run_command()
        self.assertEqual(len(self.ocean.turns), 2)
        self.assertEqual(len({turn['session_id'] for turn in self.ocean.turns.values()}), 1)

    def test_a_long_answer_comes_from_the_session(self):
        self.ocean.end['result'].update(text='and the end\n', truncated=True)
        self.ocean.transcript = LONG
        self.run_command()
        self.assertEqual(self.sent[0][2], 'the beginning\nand the end')

    def test_no_text_is_said(self):
        self.ocean.end['result']['text'] = '\n'
        self.run_command()
        self.assertEqual(self.sent[0][2], PLACEHOLDER)

    def test_what_went_wrong_is_told_once(self):
        def fail(kind, error, turns, **changes):
            self.ocean = FakeOcean(self)
            self.sent.clear()
            for name, value in changes.items():
                setattr(self.ocean, name, value)
            with self.subTest(kind=kind, error=error), \
                    mock.patch.object(router, 'DAEMON_URL', self.ocean.url):
                code, printed = self.run_command()
                self.assertEqual((code, printed['kind']), (1, kind))
                self.assertIn(error, printed['error'])
                self.assertEqual(len(self.sent), 1)
                self.assertIn(error, self.sent[0][2])
                self.assertEqual(len(self.ocean.turns), turns)

        fail('daemon_too_old', 'too old', 0, level=2)
        fail('refused', 'try again shortly', 0, refusal=(409, 'busy; try again shortly'))
        fail('refused', 'message_not_saved', 0, refusal=(503, 'message_not_saved'))
        fail('unknown', 'message_lookup_failed', 0, refusal=(503, 'message_lookup_failed'))
        fail('unknown', 'no answer', 1, lose={('POST', n) for n in range(1, 4)})
        fail('failed', 'provider_error', 1, end={'state': 'failed', 'reason': 'provider_error'})
        fail('interrupted', 'daemon_restarted', 1,
             end={'state': 'interrupted', 'reason': 'daemon_restarted'})

    def test_a_turn_that_takes_too_long_is_stopped(self):
        self.ocean.end = {'state': 'running'}
        self.ocean.lose = {('POST', 2)}
        with mock.patch.object(router, 'DAEMON_TIMEOUT', 0.2):
            code, printed = self.run_command()
        self.assertEqual((code, printed['kind']), (1, 'timeout'))
        self.assertIn('was stopped', self.sent[0][2])
        turn, = self.ocean.turns
        self.assertEqual([r[:2] for r in self.ocean.requests if 'cancel' in r[1]],
                         [('POST', f'/v1/requests/{turn}/cancel')] * 2)

    def test_a_turn_that_ends_just_before_it_is_stopped_gives_its_answer(self):
        self.ocean.ended, self.ocean.end = self.ocean.end, {'state': 'running'}
        with mock.patch.object(router, 'DAEMON_TIMEOUT', 0.2):
            code, printed = self.run_command()
        self.assertEqual((code, printed['ok']), (0, True))
        self.assertIn('the answer', self.sent[0][2])

    def test_a_turn_that_cannot_be_stopped_may_still_run(self):
        self.ocean.end = {'state': 'running'}
        self.ocean.lose = {('POST', n) for n in range(2, 5)}
        with mock.patch.object(router, 'DAEMON_TIMEOUT', 0.2):
            code, printed = self.run_command()
        self.assertEqual((code, printed['kind']), (1, 'timeout'))
        (_, _, told), = self.sent
        self.assertNotIn('was stopped', told)
        self.assertIn('may still run', told)
        self.assertIn(router.session_id_for('slack:ask:C1:1.2'), told)

    def test_a_daemon_that_is_not_there(self):
        with mock.patch.object(router, 'DAEMON_URL', 'http://127.0.0.1:1'):
            code, printed = self.run_command()
        self.assertEqual((code, printed['kind']), (1, 'daemon_down'))


class SplitRouterArgsTests(unittest.TestCase):
    def test_defaults_for_empty_input(self):
        opts, slash, rest = router._split_router_args([])
        self.assertEqual(opts, {'dry': False, 'channel': None,
                                'thread_ts': None, 'session_key': None})
        self.assertIsNone(slash)
        self.assertEqual(rest, [])

    def test_router_flags_then_slash(self):
        opts, slash, rest = router._split_router_args(
            ['--dry-run', '--channel', 'C1', '--thread-ts', '1.2',
             '--session-key', 'k', '/ship'])
        self.assertEqual(opts, {'dry': True, 'channel': 'C1',
                                'thread_ts': '1.2', 'session_key': 'k'})
        self.assertEqual(slash, '/ship')
        self.assertEqual(rest, [])

    def test_everything_after_slash_is_verbatim(self):
        after = ['--channel', 'C9', '--dry-run', '--thread-ts', 'x', 'tail']
        opts, slash, rest = router._split_router_args(
            ['--channel', 'C1', '/ship'] + after)
        self.assertEqual(opts['channel'], 'C1')
        self.assertFalse(opts['dry'])
        self.assertIsNone(opts['thread_ts'])
        self.assertEqual(slash, '/ship')
        self.assertEqual(rest, after)

    def test_flag_only_input_returns_no_slash(self):
        opts, slash, rest = router._split_router_args(
            ['--dry-run', '--channel', 'C1'])
        self.assertTrue(opts['dry'])
        self.assertEqual(opts['channel'], 'C1')
        self.assertIsNone(slash)
        self.assertEqual(rest, [])

    def test_valued_flag_without_value_dies(self):
        for flag in ('--channel', '--thread-ts', '--session-key'):
            with self.subTest(flag=flag):
                err = io.StringIO()
                with contextlib.redirect_stderr(err), \
                        self.assertRaises(SystemExit) as cm:
                    router._split_router_args(['--dry-run', flag])
                self.assertEqual(cm.exception.code, 1)
                payload = json.loads(err.getvalue())
                self.assertFalse(payload['ok'])
                self.assertIn(flag, payload['error'])


if __name__ == '__main__':
    unittest.main()
