"""Test harness: a fake OpenAI-compatible model server and a pilot wired to
the fake helper. Everything stays on 127.0.0.1 and in temp directories."""

import http.server
import json
import os
import re
import shutil
import socketserver
import sys
import tempfile
import threading
import time

from pilot.config import Config
from pilot.deskd_client import DeskdClient
from pilot.journal import Journal
from pilot.loop import Pilot
from pilot.model import ModelClient

HERE = os.path.dirname(os.path.abspath(__file__))
FAKE_DESKD = os.path.join(HERE, "fake_deskd.py")


def chunks(text, size=12, delay=0.0):
    return [(text[i:i + size], delay) for i in range(0, len(text), size)]


def reply(obj, size=12, delay=0.0):
    return chunks(json.dumps(obj), size, delay)


class _Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do_GET(self):
        body = json.dumps({"data": [{"id": "fake-model"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        srv = self.server.owner
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n) or b"{}")
        rec = {"t": time.time(), "body": body, "end": None, "aborted": False}
        with srv.lock:
            srv.requests.append(rec)
            idx = len(srv.requests) - 1
        plan = srv.rule(body, idx, srv)
        if isinstance(plan, dict) and plan.get("status"):
            data = json.dumps({"error": plan.get("message", "err")}).encode()
            self.send_response(plan["status"])
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        pre = 0.0
        if isinstance(plan, dict):
            pre = plan.get("delay", 0.0)
            plan = plan.get("chunks", [])
        if pre:
            time.sleep(pre)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        try:
            for piece, delay in plan:
                if delay:
                    time.sleep(delay)
                ev = {"choices": [{"index": 0, "delta": {"content": piece}}]}
                self._chunk(("data: %s\n\n" % json.dumps(ev)).encode())
            self._chunk(b"data: [DONE]\n\n")
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            rec["aborted"] = True
        rec["end"] = time.time()

    def _chunk(self, data):
        self.wfile.write(("%x\r\n" % len(data)).encode() + data + b"\r\n")
        self.wfile.flush()


class _Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def handle_error(self, request, client_address):
        pass  # the pilot cancels streams on purpose


class FakeModel(object):
    def __init__(self, rule):
        self.rule = rule
        self.requests = []
        self.lock = threading.Lock()
        self.state = {}
        self.httpd = _Server(("127.0.0.1", 0), _Handler)
        self.httpd.owner = self
        self.url = "http://127.0.0.1:%d" % self.httpd.server_address[1]
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()


# ---- reading the pilot's prompts --------------------------------------------

def last_user_text(body):
    m = body["messages"][-1]["content"]
    if isinstance(m, list):
        return "".join(p.get("text", "") for p in m if p.get("type") == "text")
    return m


def has_image(body):
    m = body["messages"][-1]["content"]
    return isinstance(m, list) and any(p.get("type") == "image_url" for p in m)


def goal_text(body):
    msgs = body["messages"]
    return msgs[1]["content"] if len(msgs) > 1 else ""


def is_merge(body):
    return "Decide whether the new words" in body["messages"][0]["content"]


_EL = re.compile(r'^\[?(\d+)\]? (\w+)(?: "([^"]*)")?(?: =(\S.*?))?(?: \(([a-z,]+)\))?(?: @\d+,\d+)?$', re.M)


def elements(body):
    out = []
    for m in _EL.finditer(last_user_text(body)):
        out.append({"idx": int(m.group(1)), "role": m.group(2), "label": m.group(3) or "",
                    "value": m.group(4) or "", "flags": (m.group(5) or "").split(",")})
    return out


def find(body, label_substr, role=None):
    for e in elements(body):
        if label_substr.lower() in e["label"].lower() and (role is None or e["role"] == role):
            return e["idx"]
    return None


def frontmost(body):
    m = re.search(r"^Frontmost app: (.*)$", last_user_text(body), re.M)
    return m.group(1) if m else None


# ---- harness -----------------------------------------------------------------

class Harness(object):
    def __init__(self, rule, **cfg_over):
        self.tmp = tempfile.mkdtemp(prefix="pilot-test-")
        self.model = FakeModel(rule)
        cfg = Config()
        cfg.state_dir = os.path.join(self.tmp, "state")
        cfg.resume_after_idle_ms = 300
        cfg.resume_after_move_ms = 120
        cfg.medium_review_ms = 400
        cfg.high_review_ms = 1500
        cfg.model_timeout_s = 3.0
        cfg.model_total_timeout_s = 10.0
        cfg.mode = "ax"
        cfg.auto_context_s = 0
        cfg.place_search = False     # tests never walk the real home folder
        cfg.open_wait_ms = 150
        cfg.restate = False          # one model call per look unless a test asks for the second pass
        cfg.plan_first = False       # nor a planning call before the first look's reply
        cfg.place_index = False
        cfg.done_untouched_check = False   # most tests end with a bare done
        cfg.goto_panel_wait_ms = 300
        cfg.goto_field_wait_ms = 10
        for k, v in cfg_over.items():
            setattr(cfg, k, v)
        self.cfg = cfg
        self.deskd = DeskdClient(argv=[sys.executable, FAKE_DESKD]).start()
        self.planner = ModelClient(self.model.url, "fake-model", None, cfg.model_timeout_s,
                                   cfg.model_total_timeout_s, cfg.max_tokens)
        self.events = []
        self.ev_lock = threading.Condition()
        self.pilot = Pilot(cfg, self.deskd, self.planner, None, Journal(cfg.state_dir))
        self.pilot.subscribe(self._on_event)
        self.pilot.start()

    def _on_event(self, ev):
        with self.ev_lock:
            self.events.append(ev)
            self.ev_lock.notify_all()

    def wait_event(self, pred, timeout=10.0, start=0):
        deadline = time.monotonic() + timeout
        with self.ev_lock:
            while True:
                for ev in self.events[start:]:
                    if pred(ev):
                        return ev
                rem = deadline - time.monotonic()
                if rem <= 0:
                    raise AssertionError("timed out waiting for event; got: %s" %
                                         [e.get("event") for e in self.events[-30:]])
                self.ev_lock.wait(rem)

    def wait_done(self, task_id=None, timeout=10.0):
        return self.wait_event(lambda e: e["event"] == "task_done" and
                               (task_id is None or e.get("task_id") == task_id), timeout)

    def fake(self, method, params=None):
        return self.deskd.call(method, params or {})

    def world(self):
        return self.fake("_fake.world")

    def input_log(self):
        return self.fake("_fake.log")["log"]

    def close(self):
        try:
            self.pilot.shutdown()
        finally:
            self.deskd.close()
            self.model.close()
            shutil.rmtree(self.tmp, ignore_errors=True)
