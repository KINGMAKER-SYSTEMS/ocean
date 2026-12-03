#!/usr/bin/env python3
"""Offline harness regression tests; no daemon, Tailscale or credentials needed."""
import hashlib
import importlib.util
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location(
    "harness", Path(__file__).with_name("multiplayer-two-daemon.py"))
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


class HarnessTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.root = Path(cls.temporary.name)
        cls.pins = harness.identities(cls.root)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def serve_once(self, name, callback):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(self.root / name / "node.pem", self.root / name / "node.key")
        context.load_verify_locations(self.root / "ca.pem")
        context.verify_mode = ssl.CERT_REQUIRED
        observed = []
        errors = []
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(5)

            def run():
                try:
                    raw, _ = listener.accept()
                    with raw:
                        try:
                            with context.wrap_socket(raw, server_side=True) as stream:
                                stream.settimeout(5)
                                observed.append(hashlib.sha256(stream.getpeercert(binary_form=True)).hexdigest())
                                request = stream.recv(4096)
                                observed.append(request)
                                if request:
                                    body = b'{"error":"room_access_denied"}'
                                    stream.sendall(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: " +
                                                   str(len(body)).encode() + b"\r\nConnection: close\r\n\r\n" + body)
                        except ssl.SSLError:
                            observed.append("TLS rejected")
                except BaseException as error:
                    errors.append(error)

            thread = threading.Thread(target=run, daemon=True)
            thread.start()
            try:
                callback(listener.getsockname()[1])
            finally:
                thread.join(timeout=7)
            self.assertFalse(thread.is_alive(), "fixture server did not stop")
            self.assertEqual(errors, [])
        return observed

    def request(self, name, port, pin=None, client=True):
        peer = "b" if name == "a" else "a"
        return harness.tls_request(
            "127.0.0.1", port, f"node-{name}.test", self.root / "ca.pem",
            pin or self.pins[name], self.root / peer / "node.pem" if client else None,
            self.root / peer / "node.key" if client else None)

    def test_distinct_identities_are_presented_in_both_directions(self):
        self.assertNotEqual(self.pins["a"], self.pins["b"])
        for name, peer in (("a", "b"), ("b", "a")):
            with self.subTest(name=name):
                seen = self.serve_once(name, lambda port: self.assertEqual(self.request(name, port)[0], 401))
                self.assertEqual(seen[0], self.pins[peer])
                self.assertIn(b"GET /v1/rooms/persistent HTTP/1.1", seen[1])
                self.assertEqual((self.root / name / "node.key").stat().st_mode & 0o777, 0o600)

    def test_wrong_pin_sends_no_http(self):
        def probe(port):
            with self.assertRaisesRegex(RuntimeError, "pin mismatch"):
                self.request("a", port, self.pins["b"])
        seen = self.serve_once("a", probe)
        self.assertEqual(seen, [self.pins["b"], b""])

    def test_missing_client_certificate_fails_tls_not_http(self):
        def probe(port):
            with self.assertRaises((ssl.SSLError, ConnectionError, harness.http.client.HTTPException)):
                self.request("a", port, client=False)
        self.assertEqual(self.serve_once("a", probe), ["TLS rejected"])

    def test_startup_failure_stops_first_child_and_removes_temporary_state(self):
        running = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        exited = subprocess.Popen([sys.executable, "-c", "pass"])
        exited.wait(timeout=5)
        def fixture_identities(root):
            for name in ("a", "b"):
                (root / name).mkdir()
            return self.pins

        try:
            with mock.patch.object(harness, "identities", side_effect=fixture_identities), \
                 mock.patch.object(harness.socket, "socket") as sockets, \
                 mock.patch.object(harness.subprocess, "Popen", side_effect=[running, exited]) as spawn, \
                 mock.patch.object(harness, "plain_request", return_value=(200, b"")), \
                 mock.patch("builtins.print"):
                sockets.return_value.getsockname.return_value = ("100.64.0.1", 12345)
                with self.assertRaisesRegex(RuntimeError, "daemon b exited"):
                    harness.local_run(Path(sys.executable).resolve(), "100.64.0.1")
            self.assertIsNotNone(running.returncode)
            self.assertEqual(len(spawn.call_args_list), 2)
            for call in spawn.call_args_list:
                self.assertFalse(call.kwargs["cwd"].exists(), "temporary home was retained")
                env = call.kwargs["env"]
                self.assertNotIn("OPENAI_API_KEY", env)
                self.assertNotIn("OCEAN_YOLO", env)
                self.assertTrue(env["OCEAN_DB_PATH"].startswith(env["OCEAN_CONFIG_DIR"]))
            self.assertNotEqual(spawn.call_args_list[0].kwargs["env"]["OCEAN_CONFIG_DIR"],
                                spawn.call_args_list[1].kwargs["env"]["OCEAN_CONFIG_DIR"])
        finally:
            harness.stop_children([running, exited])

    def test_cleanup_reaps_only_owned_children_including_already_exited_child(self):
        running = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        exited = subprocess.Popen([sys.executable, "-c", "pass"])
        exited.wait(timeout=5)
        try:
            harness.stop_children([running, exited])
            self.assertIsNotNone(running.returncode)
            self.assertEqual(exited.returncode, 0)
            harness.stop_children([running, exited])
        finally:
            harness.stop_children([running, exited])


if __name__ == "__main__":
    unittest.main()
