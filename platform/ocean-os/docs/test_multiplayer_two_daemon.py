#!/usr/bin/env python3
"""Offline harness regression tests; no daemon, tailnet or installed state."""
import importlib.util
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

spec = importlib.util.spec_from_file_location("harness", Path(__file__).with_name("multiplayer-two-daemon.py"))
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


class HarnessTests(unittest.TestCase):
    def test_distinct_certificates_and_private_keys(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pins = harness.identities(root)
            self.assertNotEqual(*pins)
            for name in ("a", "b"):
                self.assertEqual((root / name / "node.key").stat().st_mode & 0o777, 0o600)
                harness.openssl(root, "verify", "-CAfile", "ca.pem", f"{name}/node.pem")

    def test_tls_probe_checks_live_pin_before_sending_http(self):
        context = MagicMock()
        stream = context.wrap_socket.return_value.__enter__.return_value
        stream.getpeercert.return_value = b"different live certificate"
        with patch.object(harness.ssl, "create_default_context", return_value=context), \
                patch.object(harness.socket, "create_connection"):
            with self.assertRaisesRegex(RuntimeError, "certificate pin mismatch"):
                harness.tls_probe(Path("/fixture"), "a", "100.64.0.1", 1234, "0" * 64)
            stream.sendall.assert_not_called()
            expected = harness.hashlib.sha256(b"different live certificate").hexdigest()
            stream.recv.return_value = b"HTTP/1.1 403 Forbidden\r\n"
            self.assertTrue(harness.tls_probe(Path("/fixture"), "a", "100.64.0.1", 1234,
                                               expected).startswith(b"HTTP/1.1 403"))
            self.assertIn(b"Host: 100.64.0.1:1234\r\n", stream.sendall.call_args.args[0])

    def test_ports_never_reuse_reserved_or_occupied_port(self):
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1", 0))
            used = {occupied.getsockname()[1]}
            first = harness.free_port("127.0.0.1", used)
            second = harness.free_port("127.0.0.1", used)
            self.assertNotEqual(first, second)
            self.assertEqual(len(used), 3)

    def test_stop_reaps_only_owned_child(self):
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        try:
            harness.stop([child])
            self.assertIsNotNone(child.poll())
            harness.stop([child])  # idempotent cleanup after failure
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()

    def test_startup_failure_stops_child_and_removes_fixture(self):
        children = []
        real_popen = subprocess.Popen

        def launch(*args, **kwargs):
            # Do not intercept OpenSSL; substitute just the candidate daemon.
            if args[0] == ["/candidate"]:
                child = real_popen([sys.executable, "-c", "raise SystemExit(17)"], **kwargs)
                children.append((child, kwargs["cwd"]))
                return child
            return real_popen(*args, **kwargs)

        with patch.object(harness.subprocess, "Popen", side_effect=launch):
            with self.assertRaisesRegex(RuntimeError, "candidate exited: 17"):
                harness.run(Path("/candidate"), "127.0.0.1")
        self.assertEqual(len(children), 2)
        for child, cwd in children:
            self.assertIsNotNone(child.poll())
            self.assertFalse(cwd.exists())

    def test_reject_installed_binary(self):
        with patch.object(sys, "argv", ["harness", "--daemon", sys.executable,
                                       "--room-ip", "127.0.0.1"]):
            with self.assertRaises(SystemExit) as error:
                harness.main()
        self.assertEqual(error.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
