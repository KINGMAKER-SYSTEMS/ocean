"""Offline regressions for shared Slack transport and courier resume safety."""
import argparse
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import ssl
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import urllib.error

COURIERS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(COURIERS / 'transport'))
import slack

spec = importlib.util.spec_from_file_location(
    'courier', COURIERS / 'file-courier/harness/courier.py')
courier = importlib.util.module_from_spec(spec)
spec.loader.exec_module(courier)


class SlackTests(unittest.TestCase):
    def setUp(self):
        self.client = slack.Slack(token='test-token')

    def test_network_errors_are_results_not_exceptions(self):
        errors = [urllib.error.URLError('DNS'), ConnectionRefusedError(),
                  ssl.SSLError('TLS'), TimeoutError()]
        for error in errors:
            with self.subTest(error=error), patch.object(
                slack.urllib.request, 'urlopen', side_effect=error
            ) as opened:
                self.assertEqual(self.client.call('auth.test'),
                                 {'ok': False, 'error': 'network_error'})
                self.assertEqual(opened.call_count, 1)

    def test_invalid_response_is_network_error(self):
        for body in (b'not json', b'\xff', b'[]', b'null'):
            with self.subTest(body=body), patch.object(
                slack.urllib.request, 'urlopen'
            ) as opened:
                opened.return_value.__enter__.return_value.read.return_value = body
                self.assertEqual(self.client.call('auth.test')['error'], 'network_error')

    def test_persistent_http_429_is_bounded(self):
        error = urllib.error.HTTPError('https://example.test', 429, 'limited',
                                       {'Retry-After': '7'}, None)
        with patch.object(slack.urllib.request, 'urlopen', side_effect=error) as opened, \
                patch.object(slack.time, 'sleep') as sleep:
            self.assertEqual(self.client.call('auth.test', max_tries=3)['error'], 'ratelimited')
            self.assertEqual(opened.call_count, 3)
            self.assertEqual(sleep.call_args_list, [unittest.mock.call(7)] * 2)

    def test_retry_budget_is_shared_and_success_returns_immediately(self):
        for responses, calls, sleeps in [
            ([{'ok': False, 'error': 'internal_error'},
              {'ok': False, 'error': 'ratelimited'}, {'ok': True}], 3, 2),
            ([{'ok': True}], 1, 0),
            ([{'ok': False, 'error': 'missing_scope'}], 1, 0),
            ([{'ok': False, 'error': 'ratelimited'}], 1, 0),
        ]:
            with self.subTest(responses=responses), patch.object(
                self.client, '_api', side_effect=responses
            ) as api, patch.object(slack.time, 'sleep') as sleep:
                self.client.call('auth.test', max_tries=calls)
                self.assertEqual(api.call_count, calls)
                self.assertEqual(sleep.call_count, sleeps)

    def test_upload_preserves_unknown_completion_id(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'payload.txt'
            path.write_text('payload')
            for result in ({'ok': False, 'error': 'network_error'}, {'ok': True}):
                with self.subTest(result=result), patch.object(
                    self.client, 'call', side_effect=[
                        {'ok': True, 'upload_url': 'https://example.test', 'file_id': 'FTEST'},
                        result]
                ) as call, patch.object(self.client, '_post_bytes', return_value=True):
                    response = self.client.upload_file('CHANNEL', path)
                    self.assertEqual(call.call_count, 2)
                    if result['ok']:
                        self.assertEqual(response, result)
                    else:
                        self.assertEqual(response['error'], 'completion_unknown')
                        self.assertEqual(response['file_id'], 'FTEST')


class ResumeTests(unittest.TestCase):
    def test_unknown_completion_survives_rerun_and_batch_continues(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'a.txt'
            path.write_text('uncertain')
            delivered = Path(directory) / 'b.txt'
            delivered.write_text('delivered')
            args = argparse.Namespace(dir=directory, channel='CHANNEL', thread_ts=None,
                                      comment=None, delete=True, pace=0)
            client = Mock()
            client.upload_file.side_effect = [
                {'ok': False, 'error': 'completion_unknown', 'file_id': 'FTEST'},
                {'ok': True}]
            with patch.object(courier, 'client_or_die', return_value=client), \
                    patch.object(courier.time, 'sleep'), contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaises(SystemExit) as exit:
                    courier.cmd_send(args)
                self.assertEqual(exit.exception.code, 2)
                self.assertEqual(client.upload_file.call_count, 2)
                self.assertTrue(path.exists())
                self.assertFalse(delivered.exists())
                ledger = Path(directory) / 'courier.ledger'
                record = json.loads(ledger.read_text().splitlines()[0].removeprefix('pending:'))
                self.assertEqual(record['file_id'], 'FTEST')
                client.reset_mock()
                with self.assertRaises(SystemExit):
                    courier.cmd_send(args)
                client.upload_file.assert_not_called()
                self.assertTrue(path.exists())
                self.assertTrue(ledger.exists())

    def test_legacy_success_ledger_still_skips_files(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'a.txt'
            path.write_text('already sent')
            (Path(directory) / 'courier.ledger').write_text(str(path) + '\n')
            args = argparse.Namespace(dir=directory, channel='CHANNEL', thread_ts=None,
                                      comment=None, delete=False, pace=0)
            client = Mock()
            with patch.object(courier, 'client_or_die', return_value=client), \
                    contextlib.redirect_stdout(io.StringIO()):
                courier.cmd_send(args)
            client.upload_file.assert_not_called()


if __name__ == '__main__':
    unittest.main()
