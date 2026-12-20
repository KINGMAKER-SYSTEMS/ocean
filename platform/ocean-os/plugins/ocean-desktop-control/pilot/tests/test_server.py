import os
import stat
import subprocess
import sys
import time
import unittest

from pilot.server import ControlClient, ControlServer
from pilot.tests.helpers import Harness, find, frontmost, reply

PLUGIN_DIR = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def mail_rule(h):
    def rule(body, idx, srv):
        if h[0].world()["mail"]["sent"]:
            return reply({"actions": [{"do": "done", "summary": "sent"}]})
        if frontmost(body) == "Mail":
            return reply({"actions": [{"do": "press", "target": find(body, "Send")}]})
        return reply({"actions": [{"do": "activate", "app": "Mail"}]})
    return rule


class ServerTests(unittest.TestCase):
    def setUp(self):
        box = [None]
        self.h = Harness(mail_rule(box), high_review_ms=5000)
        box[0] = self.h
        self.path = os.path.join(self.h.tmp, "s", "pilot.sock")
        self.srv = ControlServer(self.h.pilot, self.path).start()

    def tearDown(self):
        self.srv.close()
        self.h.close()

    def _wait(self, c, pred, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            ev = c.next_event(timeout=0.5)
            if ev is not None and pred(ev):
                return ev
        raise AssertionError("event not seen")

    def test_round_trip_and_fanout(self):
        st = os.stat(self.path)
        self.assertEqual(stat.S_IMODE(st.st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(os.path.dirname(self.path)).st_mode), 0o700)
        a = ControlClient(self.path)
        b = ControlClient(self.path)
        s = a.request("status")["result"]
        for k in ("state", "task", "review", "last_error", "session_id", "models", "deskd", "stopped_by"):
            self.assertIn(k, s)
        self.assertEqual(s["models"]["planner"], "fake-model")
        r = a.request("decide", {"decision": "allow"})
        self.assertEqual(r["error"]["code"], "no_review")
        r = a.request("say", {"text": "send the email", "source": "text"})["result"]
        self.assertIn("turn_id", r)
        tid = r["task_id"]
        # both clients see the review
        self._wait(a, lambda e: e["event"] == "review")
        ev = self._wait(b, lambda e: e["event"] == "review")
        self.assertEqual(ev["task_id"], tid)
        self.assertEqual(b.request("status")["result"]["review"]["risk"], "high")
        # decide over the socket is recorded as an api decision
        self.assertEqual(b.request("decide", {"decision": "allow"})["result"], {"decision": "allow"})
        rr = self._wait(a, lambda e: e["event"] == "review_result")
        self.assertEqual((rr["decision"], rr["via"]), ("allow", "api"))
        done = self._wait(a, lambda e: e["event"] == "task_done")
        self.assertTrue(done["ok"])
        self.assertTrue(self.h.world()["mail"]["sent"])
        t = a.request("tasks", {"limit": 5})["result"]["tasks"]
        self.assertEqual(t[0]["id"], tid)
        self.assertEqual(t[0]["state"], "done")
        hi = a.request("history", {"task_id": tid})["result"]
        self.assertEqual(hi["task_id"], tid)
        self.assertTrue(any(e.get("event") == "review_result" and e.get("via") == "api" for e in hi["entries"]))
        # stop / resume and the stop latch over the socket
        self.assertEqual(a.request("stop")["result"], {"state": "stopped", "already": False})
        self.assertEqual(a.request("stop")["result"], {"state": "stopped", "already": True})
        r = a.request("say", {"text": "hello", "source": "agent"})
        self.assertEqual(r["error"]["code"], "stopped")
        self.assertEqual(a.request("status")["result"]["stopped_by"], "api")
        self.assertEqual(a.request("resume")["result"]["state"], "idle")
        r = a.request("continue", {"task_id": "nope", "text": "x"})
        self.assertEqual(r["error"]["code"], "not_found")
        r = a.request("bogus")
        self.assertEqual(r["error"]["code"], "bad_request")
        a.close()
        b.close()

    def test_agent_say_during_review_is_refused(self):
        a = ControlClient(self.path)
        a.request("say", {"text": "send the email"})
        self._wait(a, lambda e: e["event"] == "review")
        r = a.request("say", {"text": "yes", "source": "agent"})
        self.assertEqual(r["error"]["code"], "review_open")
        self.assertIsNotNone(a.request("status")["result"]["review"])
        a.request("decide", {"decision": "deny"})
        rr = self._wait(a, lambda e: e["event"] == "review_result")
        self.assertEqual((rr["decision"], rr["via"]), ("deny", "api"))
        self.assertFalse(self.h.world()["mail"]["sent"])
        a.close()


class CliTests(unittest.TestCase):
    def test_cli_help_and_serve_requires_model(self):
        env = dict(os.environ)
        for k in ("DESKTOP_PILOT_MODEL_URL", "OCEAN_MESH_PEERS", "DESKTOP_PILOT_MODEL_PEER"):
            env.pop(k, None)
        r = subprocess.run([sys.executable, "-m", "pilot", "--help"], cwd=PLUGIN_DIR,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, timeout=30)
        self.assertEqual(r.returncode, 0)
        for cmd in ("serve", "say", "stop", "resume", "decide", "status", "tasks", "history",
                    "continue", "watch", "hear"):
            self.assertIn(cmd, r.stdout.decode())

    def test_cli_against_live_server(self):
        h = Harness(lambda b, i, s: reply({"actions": [{"do": "done", "summary": "cli ok"}]}))
        path = os.path.join(h.tmp, "c.sock")
        srv = ControlServer(h.pilot, path).start()
        try:
            env = dict(os.environ, DESKTOP_PILOT_SOCKET=path)
            r = subprocess.run([sys.executable, "-m", "pilot", "say", "--wait", "do a thing"],
                               cwd=PLUGIN_DIR, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               env=env, timeout=30)
            out = r.stdout.decode()
            self.assertEqual(r.returncode, 0, out + r.stderr.decode())
            self.assertIn('"summary": "cli ok"', out)
            self.assertIn("first_action_ms", out)
            r = subprocess.run([sys.executable, "-m", "pilot", "status"], cwd=PLUGIN_DIR,
                               stdout=subprocess.PIPE, env=env, timeout=30)
            self.assertIn('"session_id"', r.stdout.decode())
        finally:
            srv.close()
            h.close()


if __name__ == "__main__":
    unittest.main()
