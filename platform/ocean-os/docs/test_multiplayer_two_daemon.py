#!/usr/bin/env python3
"""Offline harness regression tests; no Ocean service or Tailscale needed."""
import importlib.util
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("harness", Path(__file__).with_name("multiplayer-two-daemon.py"))
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


class HarnessTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.root = Path(cls.temporary.name)
        cls.pins = harness.certificates(cls.root, "127.0.0.1")

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def probe(self, pin, authenticated=True):
        """One real mutual-TLS fixture socket, recording any received HTTP bytes."""
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(self.root / "a/node.pem", self.root / "a/node.key")
        context.load_verify_locations(self.root / "ca.pem")
        context.verify_mode = ssl.CERT_REQUIRED
        received = []
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            listener.settimeout(5)

            def serve():
                with listener.accept()[0] as tcp:
                    try:
                        with context.wrap_socket(tcp, server_side=True) as stream:
                            stream.settimeout(5)
                            data = stream.recv(4096)
                            received.append(data)
                            if data:
                                stream.sendall(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    except (ssl.SSLError, ConnectionError):
                        pass

            thread = threading.Thread(target=serve)
            thread.start()
            try:
                return harness.tls_get(
                    "127.0.0.1", listener.getsockname()[1], self.root / "ca.pem", pin,
                    self.root / "b/node.pem" if authenticated else None,
                    self.root / "b/node.key" if authenticated else None)
            finally:
                thread.join(timeout=7)
                self.assertFalse(thread.is_alive())
                self.received = received

    def test_distinct_keys_and_authenticated_probe(self):
        self.assertNotEqual(*self.pins)
        self.assertNotEqual((self.root / "a/node.key").read_bytes(),
                            (self.root / "b/node.key").read_bytes())
        self.assertEqual(0o600, (self.root / "a/node.key").stat().st_mode & 0o777)
        self.assertEqual(401, self.probe(self.pins[0]))
        self.assertIn(harness.ROOM_PATH.encode(), self.received[0])

    def test_wrong_pin_sends_no_http(self):
        with self.assertRaisesRegex(RuntimeError, "pin mismatch"):
            self.probe(self.pins[1])
        self.assertFalse(any(self.received))

    def test_missing_client_certificate_fails_tls(self):
        with self.assertRaises((ssl.SSLError, ConnectionError, harness.http.client.HTTPException)):
            self.probe(self.pins[0], authenticated=False)
        self.assertFalse(any(self.received))

    def test_environment_excludes_ambient_credentials_and_authority(self):
        with patch.dict(os.environ, {"OPENAI_API_KEY": "secret", "OCEAN_YOLO": "1",
                                    "OCEAN_CONFIG_DIR": "/live", "HTTPS_PROXY": "http://proxy",
                                    "OCEAN_ROOM_LOCAL_CLIENTS": "1"}):
            a = harness.child_environment(self.root / "a", 14001, "100.64.0.1", 14002)
            b = harness.child_environment(self.root / "b", 14003, "100.64.0.1", 14004)
        for key in ("OPENAI_API_KEY", "HTTPS_PROXY", "OCEAN_ROOM_LOCAL_CLIENTS"):
            self.assertNotIn(key, a)
        self.assertEqual("0", a["OCEAN_YOLO"])
        for key in ("HOME", "OCEAN_CONFIG_DIR", "OCEAN_DB_PATH", "OCEAN_TITLES_DB_PATH",
                    "OCEAN_AUTH_FILE", "OCEAN_CODEX_AUTH_FILE", "OCEAN_ROOM_TLS_DIR", "OCEAN_BIND",
                    "OCEAN_ROOM_BIND"):
            self.assertNotEqual(a[key], b[key], key)

    def test_failure_stops_only_owned_children(self):
        unrelated = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            with self.assertRaisesRegex(RuntimeError, "fixture failure"):
                with harness.children() as owned:
                    owned.append(subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"]))
                    child = owned[0]
                    raise RuntimeError("fixture failure")
            self.assertIsNotNone(child.poll())
            self.assertIsNone(unrelated.poll())
        finally:
            unrelated.terminate()
            unrelated.wait(timeout=5)

    def test_sigterm_unwinds_owned_children(self):
        ready = self.root / "child-ready"
        code = f'''import importlib.util, pathlib, signal, subprocess, sys, time
spec = importlib.util.spec_from_file_location("harness", {str(Path(harness.__file__))!r})
h = importlib.util.module_from_spec(spec)
spec.loader.exec_module(h)
signal.signal(signal.SIGTERM, h.terminate)
with h.children() as owned:
    owned.append(subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"]))
    pathlib.Path({str(ready)!r}).write_text(str(owned[0].pid))
    time.sleep(30)
'''
        runner = subprocess.Popen([sys.executable, "-c", code])
        try:
            import time
            deadline = time.monotonic() + 5
            while not ready.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(ready.exists())
            pid = int(ready.read_text())
            runner.terminate()
            self.assertEqual(143, runner.wait(timeout=15))
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)
        finally:
            if runner.poll() is None:
                runner.terminate()
                runner.wait(timeout=15)

    def test_health_failure_is_bounded(self):
        child = subprocess.Popen([sys.executable, "-c", "pass"])
        child.wait(timeout=5)
        with self.assertRaisesRegex(RuntimeError, "exited"):
            harness.wait_health(child, 1, 0.1)
        with patch.object(harness.time, "monotonic", side_effect=[0, 2]):
            with self.assertRaisesRegex(RuntimeError, "timeout"):
                harness.wait_health(child, 1, 1)


if __name__ == "__main__":
    unittest.main()
