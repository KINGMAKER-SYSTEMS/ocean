#!/usr/bin/env python3
"""Focused harness safety tests; no daemon, service or provider calls."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "two_daemon", Path(__file__).with_name("multiplayer-two-daemon.py"))
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


class HarnessTests(unittest.TestCase):
    def test_generated_certificates_have_distinct_keys_and_pins(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pins = harness.certificates(root)
            self.assertNotEqual(pins["a"], pins["b"])
            for name in ("a", "b"):
                self.assertEqual(pins[name], harness.pin(root / name / "node.pem"))
                self.assertEqual((root / name / "node.key").stat().st_mode & 0o777, 0o600)

    def test_wrong_server_pin_sends_no_http(self):
        stream = Mock()
        stream.getpeercert.return_value = b"different server certificate"
        context = Mock()
        context.wrap_socket.return_value.__enter__ = Mock(return_value=stream)
        context.wrap_socket.return_value.__exit__ = Mock(return_value=False)
        raw = Mock()
        raw.__enter__ = Mock(return_value=raw)
        raw.__exit__ = Mock(return_value=False)
        with patch.object(harness.ssl, "create_default_context", return_value=context), \
             patch.object(harness.socket, "create_connection", return_value=raw):
            with self.assertRaisesRegex(RuntimeError, "pin mismatch"):
                harness.probe(("100.64.0.1", 1234), Path("fixture"),
                              "ocean-room.test", "00" * 32)
        stream.sendall.assert_not_called()

    def test_stop_only_signals_owned_live_children_and_waits(self):
        exited, live, stalled = Mock(), Mock(), Mock()
        exited.poll.return_value = 0
        live.poll.return_value = None
        stalled.poll.return_value = None
        stalled.wait.side_effect = [harness.subprocess.TimeoutExpired("fixture", 10), 0]
        harness.stop([exited, live, stalled])
        exited.terminate.assert_not_called()
        exited.kill.assert_not_called()
        live.terminate.assert_called_once()
        live.kill.assert_not_called()
        stalled.terminate.assert_called_once()
        stalled.kill.assert_called_once()
        self.assertEqual(stalled.wait.call_count, 2)


if __name__ == "__main__":
    unittest.main()
