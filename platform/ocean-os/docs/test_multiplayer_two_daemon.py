#!/usr/bin/env python3
"""Offline tests for harness TLS probes, isolation and owned-child cleanup."""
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

SPEC = importlib.util.spec_from_file_location(
    "harness", Path(__file__).with_name("multiplayer-two-daemon.py"))
h = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(h)


class HarnessTests(unittest.TestCase):
    def test_environment_excludes_ambient_credentials_and_live_paths(self):
        with patch.dict(os.environ, {"OPENAI_API_KEY": "do-not-inherit",
                                    "OCEAN_DB_PATH": "/live/rooms.db",
                                    "OCEAN_ALLOW_REPO_CWD": "1"}):
            a = h.child_environment(Path("/scratch/a"), "100.64.0.1", 1234, 1235)
            b = h.child_environment(Path("/scratch/b"), "100.64.0.1", 1236, 1237)
        self.assertNotIn("OPENAI_API_KEY", a)
        self.assertNotIn("OCEAN_ALLOW_REPO_CWD", a)
        for key in ("HOME", "OCEAN_CONFIG_DIR", "OCEAN_DB_PATH",
                    "OCEAN_TITLES_DB_PATH", "OCEAN_AUTH_FILE", "OCEAN_BIND",
                    "OCEAN_ROOM_BIND", "OCEAN_ROOM_TLS_DIR"):
            self.assertNotEqual(a[key], b[key], key)
        self.assertEqual(a["OCEAN_UNSUPERVISED"], "1")

    def test_cleanup_reaps_only_owned_children(self):
        unrelated = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        owned = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        try:
            h.stop_children([owned])
            self.assertIsNotNone(owned.poll())
            self.assertIsNone(unrelated.poll())
            h.stop_children([owned])  # idempotent, no stale-PID signal
        finally:
            unrelated.terminate()
            unrelated.wait(timeout=5)

    def test_startup_failure_stops_first_child(self):
        children = []
        real_popen = subprocess.Popen
        def launch(*args, **kwargs):
            if children:
                raise OSError("second spawn failed")
            child = real_popen([sys.executable, "-c", "import time; time.sleep(60)"],
                               **kwargs)
            children.append(child)
            return child
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with patch.object(h, "certificates", lambda _: [
                (root / n).mkdir() for n in ("a", "b")]), \
                    patch.object(h, "pin", side_effect=["a", "b"]), \
                    patch.object(h, "unused_port", return_value=1234), \
                    patch.object(h.subprocess, "Popen", side_effect=launch):
                with self.assertRaisesRegex(OSError, "second spawn failed"):
                    h.run_pair(root, Path("/unused"), "100.64.0.1")
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(children[0].poll())

    def test_health_refuses_exited_child(self):
        child = subprocess.Popen([sys.executable, "-c", "pass"])
        child.wait(timeout=5)
        with self.assertRaisesRegex(RuntimeError, "candidate exited"):
            h.wait_health(child, 1, timeout=1)

    def test_real_tls_probes_pin_and_client_certificate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            h.certificates(root)
            a, b = root / "a", root / "b"
            self.assertNotEqual(h.pin(a / "node.pem"), h.pin(b / "node.pem"))
            self.assertEqual((a / "node.key").stat().st_mode & 0o777, 0o600)
            context = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH,
                                                 cafile=str(root / "ca.pem"))
            context.load_cert_chain(a / "node.pem", a / "node.key")
            context.verify_mode = ssl.CERT_REQUIRED
            seen, errors = [], []
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                listener.listen()
                listener.settimeout(5)
                address = f"127.0.0.1:{listener.getsockname()[1]}"
                def serve():
                    try:
                        for _ in range(3):
                            raw, _ = listener.accept()
                            with raw:
                                try:
                                    with context.wrap_socket(raw, server_side=True) as conn:
                                        request = conn.recv(4096)
                                        if request:
                                            seen.append(conn.getpeercert(binary_form=True))
                                            body = b'{"error":"room_access_denied"}'
                                            conn.sendall(b"HTTP/1.1 401 Unauthorized\r\n"
                                                         b"Content-Length: " + str(len(body)).encode()
                                                         + b"\r\nConnection: close\r\n\r\n" + body)
                                except (ssl.SSLError, ConnectionError):
                                    pass
                    except BaseException as exc:
                        errors.append(exc)
                thread = threading.Thread(target=serve, daemon=True)
                thread.start()
                status, _ = h.tls_probe(address, root / "ca.pem", b / "node.pem",
                                        b / "node.key", h.pin(a / "node.pem"))
                self.assertEqual(status, 401)
                with self.assertRaisesRegex(RuntimeError, "pin mismatch"):
                    h.tls_probe(address, root / "ca.pem", b / "node.pem",
                                b / "node.key", h.pin(b / "node.pem"))
                with self.assertRaises((ssl.SSLError, ConnectionError,
                                        h.http.client.HTTPException)):
                    h.tls_probe(address, root / "ca.pem", None, None, h.pin(a / "node.pem"))
                thread.join(timeout=6)
                self.assertFalse(thread.is_alive())
                self.assertEqual(errors, [])
                self.assertEqual(len(seen), 1)
                self.assertEqual(h.hashlib.sha256(seen[0]).hexdigest(), h.pin(b / "node.pem"))


if __name__ == "__main__":
    unittest.main()
