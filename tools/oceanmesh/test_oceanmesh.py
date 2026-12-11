"""Deterministic recovery checks; no real credentials, providers or sockets."""
import copy
import importlib.util
from pathlib import Path
import tempfile
import time
import threading
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("oceanmesh", Path(__file__).with_name("oceanmesh.py"))
mesh = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mesh)
DAY = "20261211"


class FakeBedrock:
    def __init__(self):
        self.docs = {}
        self.claim_failure = None
        self.read_failure = False
        self.final_failures = 0
        self.final_attempts = 0
        self.delay_done_response = False
        self.final_entered = threading.Event()
        self.final_release = threading.Event()
        self.final_release.set()

    def list(self, path):
        prefix = path + "/"
        return [p[len(prefix):] for p in self.docs if p.startswith(prefix)]

    def get(self, path):
        if self.read_failure and path.startswith("results/"):
            raise mesh.MeshError("synthetic read failure")
        return copy.deepcopy(self.docs.get(path))

    def put(self, path, obj, create_only=False):
        if create_only:
            if path in self.docs:
                return False
            failure, self.claim_failure = self.claim_failure, None
            if failure == "before":
                raise mesh.MeshError("synthetic HTTP 503 before write")
            self.docs[path] = copy.deepcopy(obj)
            if failure == "after":
                raise mesh.MeshError("synthetic response lost after write")
            return True
        self.final_attempts += 1
        if self.delay_done_response and obj["status"] == "done":
            self.docs[path] = copy.deepcopy(obj)
            self.final_entered.set()
            if not self.final_release.wait(3):
                raise AssertionError("test did not release persisted result response")
            return True
        if self.delay_done_response:
            self.docs[path] = copy.deepcopy(obj)
            return True
        self.final_entered.set()
        if not self.final_release.wait(3):
            raise AssertionError("test did not release final write")
        if self.final_failures:
            self.final_failures -= 1
            raise mesh.MeshError("synthetic final write failure")
        self.docs[path] = copy.deepcopy(obj)
        return True


class RecoveryTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.bedrock = FakeBedrock()
        cfg = {"device": "testbox", "seats": {"one": {"url": "unused"}},
               "default_cwd": self.tmp.name, "poll_seconds": 0}
        with patch.object(mesh, "Bedrock", return_value=self.bedrock):
            self.agent = mesh.Agent(cfg)
        self.agent.log = lambda *args: None
        self.agent.beat = lambda: None
        self.agent.recover = lambda: None
        self.calls = []
        self.called = threading.Event()
        self.patch = patch.object(mesh, "run_on_seat", side_effect=self.execute)
        self.patch.start()
        self.addCleanup(self.patch.stop)
        self.days = patch.object(mesh, "scan_days", return_value=[DAY])
        self.days.start()
        self.addCleanup(self.days.stop)
        self.sig = patch.object(mesh.signal, "signal")
        self.sig.start()
        self.addCleanup(self.sig.stop)
        self.errors = []
        self.runner = None
        self.addCleanup(self.cleanup_runner)

    def cleanup_runner(self):
        self.bedrock.final_release.set()
        self.agent.busy.clear()
        if self.runner:
            self.runner.join(4)

    def execute(self, seat, msg, timeout, cwd):
        self.calls.append(msg["id"])
        self.called.set()
        return {"status": "done", "stdout": "answer"}

    def message(self, n):
        mid = DAY + "-" + str(n)
        self.bedrock.docs[f"inbox/testbox/{DAY}/{mid}.json"] = {
            "id": mid, "to": "one@testbox", "from": "synthetic", "prompt": "test"}
        return mid

    def result(self, mid):
        return self.bedrock.docs.get(f"results/{DAY}/{mid}.json")

    def run_async(self):
        def run():
            try:
                self.agent.run(once=True)
            except Exception as error:
                self.errors.append(error)
        self.runner = threading.Thread(target=run, daemon=True)
        self.runner.start()

    def test_failed_claim_releases_reservation_and_allows_retry(self):
        mid = self.message(1)
        self.bedrock.claim_failure = "before"
        with self.assertRaises(mesh.MeshError):
            self.agent.poll()
        self.assertFalse(self.agent.busy)
        self.assertNotIn(mid, self.agent.handled)
        self.assertEqual(self.calls, [])
        self.agent.poll()
        self.assertTrue(self.bedrock.final_entered.wait(1))
        self.assertEqual(self.calls, [mid])

    def test_ambiguous_persisted_claim_is_closed_without_dispatch(self):
        first = self.message(1)
        self.bedrock.claim_failure = "after"
        with self.assertRaises(mesh.MeshError):
            self.agent.poll()
        self.assertFalse(self.agent.busy)
        self.assertEqual(self.result(first)["status"], "error")
        second = self.message(2)
        self.agent.poll()
        self.assertTrue(self.bedrock.final_entered.wait(1))
        self.assertTrue(self.called.wait(1))
        self.assertEqual(self.calls, [second])

    def test_unreadable_ambiguous_claim_is_not_replayed(self):
        first = self.message(1)
        self.bedrock.claim_failure = "after"
        self.bedrock.read_failure = True
        with self.assertRaises(mesh.MeshError):
            self.agent.poll()
        self.assertFalse(self.agent.busy)
        self.assertIn(first, self.agent.handled)
        self.bedrock.read_failure = False
        second = self.message(2)
        self.agent.poll()
        self.assertTrue(self.called.wait(1))
        self.assertEqual(self.calls, [second])
        self.assertEqual(self.result(first)["status"], "claimed")

    def test_foreign_claim_is_never_executed_or_overwritten(self):
        mid = self.message(1)
        original = self.bedrock.put
        def foreign(path, obj, create_only=False):
            if create_only:
                self.bedrock.docs[path] = dict(obj, agent="another-agent")
                raise mesh.MeshError("synthetic ambiguous foreign claim")
            return original(path, obj, create_only)
        self.bedrock.put = foreign
        with self.assertRaises(mesh.MeshError):
            self.agent.poll()
        self.assertFalse(self.agent.busy)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.result(mid)["agent"], "another-agent")
        self.assertEqual(self.result(mid)["status"], "claimed")

    def test_once_waits_until_final_answer_is_persisted(self):
        mid = self.message(1)
        self.bedrock.final_release.clear()
        self.run_async()
        self.assertTrue(self.bedrock.final_entered.wait(1))
        self.runner.join(0.7)
        self.assertTrue(self.runner.is_alive(), "--once exited before the result PUT finished")
        self.assertIn("one", self.agent.busy)
        self.bedrock.final_release.set()
        self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(self.errors, [])
        self.assertEqual(self.result(mid)["stdout"], "answer")

    def test_transient_final_write_retries_without_dispatch_replay(self):
        mid = self.message(1)
        self.bedrock.final_failures = 1
        self.agent.run(once=True)
        self.assertEqual(self.calls, [mid])
        self.assertEqual(self.result(mid)["status"], "done")
        self.assertEqual(self.bedrock.final_attempts, 2)

    def test_exhausted_final_write_is_bounded_and_once_reports_failure(self):
        mid = self.message(1)
        self.bedrock.final_failures = 100
        self.run_async()
        self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(len(self.errors), 1)
        self.assertIsInstance(self.errors[0], mesh.MeshError)
        self.assertFalse(self.agent.busy)
        self.assertEqual(self.bedrock.final_attempts, 3)
        self.assertEqual(self.calls, [mid])
        self.assertEqual(self.result(mid)["status"], "claimed")
        self.bedrock.final_failures = 0
        self.called.clear()
        second = self.message(2)
        self.agent.poll()
        self.assertTrue(self.called.wait(1))
        self.assertEqual(self.calls, [mid, second])

    def check_stop_waits_for_final_write(self, persisted):
        mid = self.message(1)
        self.bedrock.delay_done_response = persisted
        self.bedrock.final_release.clear()
        self.run_async()
        self.assertTrue(self.bedrock.final_entered.wait(1))
        self.assertEqual(self.result(mid)["status"], "done" if persisted else "claimed")
        stopped = threading.Event()
        def stop():
            self.agent.stop()
            stopped.set()
        stopper = threading.Thread(target=stop, daemon=True)
        stopper.start()
        self.assertFalse(stopped.wait(0.1), "shutdown did not flush its final writer")
        self.bedrock.final_release.set()
        self.assertTrue(stopped.wait(2))
        stopper.join(1)
        self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(self.result(mid)["status"], "done")
        self.assertEqual(self.result(mid)["stdout"], "answer")
        self.assertEqual(self.bedrock.final_attempts, 1)
        self.assertEqual(self.calls, [mid])

    def test_stop_during_final_response_does_not_overwrite_answer(self):
        self.check_stop_waits_for_final_write(persisted=True)

    def test_stop_flushes_final_write_before_persistence(self):
        self.check_stop_waits_for_final_write(persisted=False)

    def test_stop_final_write_timeout_is_bounded_without_overwrite(self):
        mid = self.message(1)
        self.bedrock.final_release.clear()
        self.run_async()
        self.assertTrue(self.bedrock.final_entered.wait(1))
        with patch.object(mesh, "SHUTDOWN_FLUSH_SECONDS", 0.05):
            started = time.monotonic()
            self.agent.stop()
            self.assertLess(time.monotonic() - started, 0.5)
        self.assertEqual(self.result(mid)["status"], "claimed")
        self.assertIn("flush timed out", self.agent.delivery_error)
        self.assertEqual(self.bedrock.final_attempts, 1)
        self.assertEqual(self.calls, [mid])
        self.bedrock.final_release.set()
        self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(self.result(mid)["status"], "done")
        self.assertEqual(len(self.errors), 1)

    def test_stop_running_seat_records_error_without_waiting_for_execution(self):
        mid = self.message(1)
        entered, release = threading.Event(), threading.Event()
        def slow_seat(*args):
            self.calls.append(mid)
            entered.set()
            release.wait(3)
            return {"status": "done", "stdout": "late answer"}
        with patch.object(mesh, "run_on_seat", side_effect=slow_seat):
            self.run_async()
            self.assertTrue(entered.wait(1))
            started = time.monotonic()
            self.agent.stop()
            self.assertLess(time.monotonic() - started, 0.5)
            self.assertEqual(self.result(mid)["status"], "error")
            self.assertIn("may still finish", self.result(mid)["error"])
            release.set()
            self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(self.result(mid)["status"], "error")
        self.assertEqual(self.calls, [mid])

    def test_once_failed_claim_reports_failure_without_hanging(self):
        self.message(1)
        self.bedrock.claim_failure = "before"
        self.run_async()
        self.runner.join(2)
        self.assertFalse(self.runner.is_alive())
        self.assertEqual(len(self.errors), 1)
        self.assertIsInstance(self.errors[0], mesh.MeshError)
        self.assertFalse(self.agent.busy)
        self.assertEqual(self.calls, [])


if __name__ == "__main__":
    unittest.main()
