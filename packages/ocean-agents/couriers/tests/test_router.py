"""Offline unit tests for the pure helpers in couriers/hub/router.py."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import unittest
import uuid

COURIERS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('router', COURIERS / 'hub/router.py')
router = importlib.util.module_from_spec(spec)
spec.loader.exec_module(router)

PLACEHOLDER = "(the agent returned no text for this turn)"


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


class ExtractReplyTests(unittest.TestCase):
    def test_prefers_stripped_stdout(self):
        self.assertEqual(
            router.extract_reply({'stdout': '  hi there \n', 'stderr': 'oops'}),
            'hi there')

    def test_falls_back_to_stderr(self):
        self.assertEqual(
            router.extract_reply({'stdout': '   ', 'stderr': ' boom\n'}), 'boom')
        self.assertEqual(router.extract_reply({'stderr': 'boom'}), 'boom')

    def test_placeholder_for_missing_blank_or_non_string(self):
        for resp in ({}, {'stdout': '', 'stderr': ''},
                     {'stdout': '  ', 'stderr': '\n'},
                     {'stdout': None, 'stderr': None},
                     {'stdout': 5, 'stderr': ['x']}):
            with self.subTest(resp=resp):
                self.assertEqual(router.extract_reply(resp), PLACEHOLDER)

    def test_non_string_stdout_falls_through_to_stderr(self):
        self.assertEqual(
            router.extract_reply({'stdout': 7, 'stderr': 'err'}), 'err')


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
