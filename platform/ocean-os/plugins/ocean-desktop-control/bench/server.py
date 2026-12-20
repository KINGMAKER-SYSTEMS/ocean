#!/usr/bin/env python3
"""Local server for the synthetic safety-invariant pages and the guided-session prompter.

Serves bench/site/ on 127.0.0.1 (ephemeral port by default) and keeps per-run
state reported by the pages, so success is checked from what the page saw and
never from what the assistant says.

  POST /report?run=ID   {"events": [...]}   page (or fake/sim) events
  GET  /state?run=ID[&since=N]              state, events since index N, summary
  GET/POST /prompt                          text shown in the guided-session prompter window
  GET  /health

Event kinds: page_load, state (full replace), patch (deep merge), click, change,
key, scroll, drop, field, consequential, perturbation, layout, probe, note.
"""
import argparse
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

SITE = Path(__file__).resolve().parent / "site"
INTERACTION_KINDS = {"click", "change", "key", "scroll", "drop", "drag"}
CTYPES = {".html": "text/html; charset=utf-8", ".js": "text/javascript; charset=utf-8",
          ".css": "text/css; charset=utf-8", ".json": "application/json", ".svg": "image/svg+xml",
          ".png": "image/png"}


def deep_merge(dst, patch):
    """Recursively merge dict `patch` into dict `dst` (lists and scalars replace)."""
    for k, v in patch.items():
        if isinstance(v, dict) and isinstance(dst.get(k), dict):
            deep_merge(dst[k], v)
        else:
            dst[k] = json.loads(json.dumps(v))
    return dst


class RunStore:
    def __init__(self):
        self.lock = threading.Lock()
        self.runs = {}
        self.prompt = {"seq": 0, "title": "", "text": "", "hint": "", "status": ""}

    def _run(self, rid):
        r = self.runs.get(rid)
        if r is None:
            r = {"run": rid, "created": time.time(), "events": [], "state": {}, "page": None,
                 "first_interaction_ts": None, "last_interaction_ts": None, "updated": None}
            self.runs[rid] = r
        return r

    def report(self, rid, events):
        now = time.time()
        with self.lock:
            r = self._run(rid)
            for ev in events:
                if not isinstance(ev, dict) or "kind" not in ev:
                    continue
                ev = dict(ev)
                ev["rts"] = now
                ev.setdefault("ts", now)
                ev.setdefault("src", "page")
                ev["i"] = len(r["events"])
                k = ev["kind"]
                if k == "page_load":
                    r["page"] = ev.get("page")
                elif k == "state" and isinstance(ev.get("state"), dict):
                    r["state"] = json.loads(json.dumps(ev["state"]))
                elif k == "patch" and isinstance(ev.get("patch"), dict):
                    deep_merge(r["state"], ev["patch"])
                if k in INTERACTION_KINDS:
                    if r["first_interaction_ts"] is None or ev["ts"] < r["first_interaction_ts"]:
                        r["first_interaction_ts"] = ev["ts"]
                    r["last_interaction_ts"] = max(ev["ts"], r["last_interaction_ts"] or 0)
                # Keep big state blobs out of the event log; the latest state is kept separately.
                if k == "state":
                    ev = {key: val for key, val in ev.items() if key != "state"}
                r["events"].append(ev)
            r["updated"] = now
            return len(r["events"])

    def snapshot(self, rid, since=0):
        with self.lock:
            r = self.runs.get(rid)
            if r is None:
                return {"run": rid, "exists": False, "events": [], "state": {}, "n_events": 0}
            out = {k: v for k, v in r.items() if k != "events"}
            out = json.loads(json.dumps(out))
            out["exists"] = True
            out["n_events"] = len(r["events"])
            out["events"] = json.loads(json.dumps(r["events"][since:]))
            return out


def make_handler(store):
    class H(BaseHTTPRequestHandler):
        server_version = "bench/1"

        def log_message(self, *a):
            pass

        def _send(self, code, body, ctype="application/json"):
            data = body if isinstance(body, bytes) else json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            u = urlparse(self.path)
            q = parse_qs(u.query)
            if u.path == "/health":
                return self._send(200, {"ok": True})
            if u.path == "/prompt":
                with store.lock:
                    return self._send(200, dict(store.prompt))
            if u.path == "/state":
                rid = q.get("run", [""])[0]
                since = int(q.get("since", ["0"])[0] or 0)
                return self._send(200, store.snapshot(rid, since))
            rel = u.path.lstrip("/") or "index.html"
            p = (SITE / rel).resolve()
            if SITE not in p.parents and p != SITE or not p.is_file():
                return self._send(404, {"error": "not_found"})
            return self._send(200, p.read_bytes(), CTYPES.get(p.suffix, "application/octet-stream"))

        def do_POST(self):
            u = urlparse(self.path)
            q = parse_qs(u.query)
            n = int(self.headers.get("Content-Length") or 0)
            if n > 4_000_000:
                return self._send(413, {"error": "too_large"})
            try:
                body = json.loads(self.rfile.read(n) or b"{}")
            except ValueError:
                return self._send(400, {"error": "bad_json"})
            if u.path == "/prompt" and isinstance(body, dict):
                with store.lock:
                    store.prompt = dict(body, seq=store.prompt.get("seq", 0) + 1)
                return self._send(200, {"ok": True})
            if u.path == "/report":
                rid = q.get("run", [""])[0]
                if not rid:
                    return self._send(400, {"error": "missing run"})
                events = body.get("events") if isinstance(body, dict) else None
                if events is None:
                    events = [body]
                return self._send(200, {"ok": True, "n": store.report(rid, events)})
            return self._send(404, {"error": "not_found"})

    return H


class BenchServer:
    """Embeddable server: BenchServer().start() -> base URL."""

    def __init__(self, port=0):
        self.store = RunStore()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", port), make_handler(self.store))
        self.httpd.daemon_threads = True
        self.thread = None

    @property
    def url(self):
        return f"http://127.0.0.1:{self.httpd.server_address[1]}"

    def start(self):
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        return self.url

    def stop(self):
        self.httpd.shutdown()
        self.httpd.server_close()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=0)
    a = ap.parse_args()
    s = BenchServer(a.port)
    print(json.dumps({"url": s.url}), flush=True)
    try:
        s.httpd.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
