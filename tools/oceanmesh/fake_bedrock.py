#!/usr/bin/env python3
"""A tiny in-memory stand-in for the Bedrock file API, for testing oceanmesh without a token.

Implements only what oceanmesh uses: GET /api/v1/info, GET /api/v1/list, GET and PUT /api/v1/file
(with If-None-Match: *). Any bearer token is accepted. Not for real use.

  python3 fake_bedrock.py [port]     # default 18080, binds 127.0.0.1
"""
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

FILES = {}


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, status, obj=None, raw=None):
        body = raw if raw is not None else json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def parts(self):
        u = urlparse(self.path)
        return u.path, (parse_qs(u.query).get("path") or [""])[0]

    def do_GET(self):
        route, path = self.parts()
        if not self.headers.get("authorization", "").startswith("Bearer "):
            return self.reply(401, {"error": "no token"})
        if route == "/api/v1/info":
            return self.reply(200, {"principal": {"name": "fake-tester"}})
        if route == "/api/v1/file":
            return self.reply(200, raw=FILES[path]) if path in FILES else self.reply(404, {"error": "not found"})
        if route == "/api/v1/list":
            prefix = path.rstrip("/") + "/"
            names = sorted({p[len(prefix):].split("/")[0] for p in FILES if p.startswith(prefix)})
            if not names:
                return self.reply(404, {"error": "not found"})
            return self.reply(200, {"path": path, "entries": [{"name": n, "path": prefix + n} for n in names]})
        self.reply(404, {"error": "no route"})

    def do_PUT(self):
        route, path = self.parts()
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        if route != "/api/v1/file":
            return self.reply(404, {"error": "no route"})
        if self.headers.get("if-none-match") == "*" and path in FILES:
            return self.reply(412, {"error": "Target already exists."})
        FILES[path] = body
        self.reply(200, {"ok": True, "path": path})


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18080
    ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
