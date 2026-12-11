#!/usr/bin/env python3
"""Offline lifecycle regressions for the acceptance driver; no live daemon access."""
import importlib.util
import os
import signal
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("harness", Path(__file__).with_name("multiplayer-two-daemon.py"))
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


class HarnessTests(unittest.TestCase):
    def test_ports_are_distinct_loopback_allocations(self):
        ports = harness.ports(4)
        self.assertEqual(len(set(ports)), 4)
        self.assertTrue(all(port > 0 for port in ports))

    def test_stop_reaps_only_owned_children(self):
        other = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        owned = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            harness.stop([owned])
            self.assertIsNotNone(owned.returncode)
            self.assertIsNone(other.poll())
            harness.stop([owned])  # already reaped is safe
        finally:
            other.terminate()
            other.wait(timeout=5)
            harness.stop([owned])

    def test_second_spawn_failure_reaps_first_and_closes_logs(self):
        children, handles, environments = [], [], []
        popen = subprocess.Popen

        def spawn(*args, **kwargs):
            handles.append(kwargs["stdout"])
            environments.append(kwargs["env"])
            self.assertEqual(Path(kwargs["cwd"]).name, "home")
            if children:
                raise OSError("second spawn failed")
            child = popen([sys.executable, "-c", "import time; time.sleep(30)"],
                          stdout=kwargs["stdout"], stderr=kwargs["stderr"])
            children.append(child)
            return child

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("a", "b"):
                (root / name).mkdir()
            with patch.object(harness, "identities", return_value=["a", "b"]), \
                 patch.dict(os.environ, {"OPENAI_API_KEY": "never-inherit", "OCEAN_YOLO": "1"}), \
                 patch.object(harness.subprocess, "Popen", side_effect=spawn):
                with self.assertRaisesRegex(OSError, "second spawn failed"):
                    harness.run("not-used", root)
            self.assertIsNotNone(children[0].returncode)
            self.assertTrue(all(handle.closed for handle in handles))
            for env in environments:
                self.assertNotIn("OPENAI_API_KEY", env)
                self.assertNotIn("OCEAN_YOLO", env)
                self.assertEqual(env["HOME"], os.environ["HOME"])
                for key in ("OCEAN_AUTH_FILE", "OCEAN_CODEX_AUTH_FILE", "XDG_CONFIG_HOME",
                            "XDG_CACHE_HOME", "XDG_DATA_HOME"):
                    self.assertTrue(Path(env[key]).is_absolute())
                    self.assertTrue(Path(env[key]).is_relative_to(root))
            for key in ("XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "OCEAN_CONFIG_DIR", "OCEAN_DB_PATH", "OCEAN_TITLES_DB_PATH",
                        "OCEAN_BIND", "OCEAN_ROOM_BIND", "OCEAN_ROOM_TLS_DIR"):
                self.assertNotEqual(environments[0][key], environments[1][key])

    def test_signal_during_spawn_is_deferred_until_child_is_registered(self):
        children = []
        popen = subprocess.Popen

        def spawn(*args, **kwargs):
            child = popen([sys.executable, "-c", "import time; time.sleep(30)"],
                          stdout=kwargs["stdout"], stderr=kwargs["stderr"])
            children.append(child)
            os.kill(os.getpid(), signal.SIGTERM)
            return child

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("a", "b"):
                (root / name).mkdir()
            with patch.object(harness, "identities", return_value=["a", "b"]), \
                 patch.object(harness.subprocess, "Popen", side_effect=spawn):
                with self.assertRaises(KeyboardInterrupt):
                    harness.run("not-used", root)
            self.assertEqual(len(children), 1)
            self.assertIsNotNone(children[0].returncode)

    def test_anonymous_tls_timeout_is_not_authentication_evidence(self):
        with patch.object(harness.socket, "create_connection"), \
             patch.object(harness.ssl, "create_default_context") as context:
            context.return_value.wrap_socket.side_effect = TimeoutError("not a TLS alert")
            with self.assertRaises(TimeoutError):
                harness.reject_anonymous_tls("127.0.0.1", 1, "node-a", "not-used")

    def test_anonymous_tls_success_fails_the_check(self):
        with patch.object(harness.socket, "create_connection"), \
             patch.object(harness.ssl, "create_default_context"):
            with self.assertRaisesRegex(RuntimeError, "handshake was accepted"):
                harness.reject_anonymous_tls("127.0.0.1", 1, "node-a", "not-used")

    def test_probe_without_required_options_fails_before_build(self):
        with patch.object(sys, "argv", ["harness", "--probe-peer", "127.0.0.1:1"]), \
             patch.object(harness, "candidate") as build:
            with self.assertRaises(SystemExit) as failure:
                harness.main()
            self.assertEqual(failure.exception.code, 2)
            build.assert_not_called()


if __name__ == "__main__":
    unittest.main()
