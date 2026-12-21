#!/usr/bin/env python3
"""Session gateway: reach a box's CDP and noVNC from another machine without publishing them.

Boxes publish CDP 9222 and noVNC 6080 on the pool host's loopback only (CDP
has no authentication). The gateway listens on the advertise address and
forwards ``/b/<session>/<capability>/cdp/<rest>`` to ``127.0.0.1:<cdp port>/<rest>``
and ``/b/<session>/<capability>/vnc/<rest>`` to ``127.0.0.1:<noVNC port>/<rest>``.
Each lease has one random capability per kind, compared in constant time; an
unknown session and a wrong capability get the same 404.

Each client connection carries one forwarded request. Its head is rewritten
(path prefix stripped, ``Host`` set to the loopback target, which Chromium's
DevTools requires, ``Connection: close`` unless it is a WebSocket upgrade),
then bytes are piped both ways until either side closes, the connection is
idle too long, or the lease ends. Std-lib only.
"""

from __future__ import annotations

import hmac
import selectors
import socket
import socketserver
import threading
import time

import pool_service as pool

DEFAULT_GATEWAY_PORT = pool.DEFAULT_GATEWAY_PORT
MAX_HEAD_BYTES = 16 * 1024
HEAD_TIMEOUT_SECONDS = 10.0
CONNECT_TIMEOUT_SECONDS = 5.0
IDLE_TIMEOUT_SECONDS = 30 * 60
LEASE_CHECK_SECONDS = 1.0
CHUNK = 64 * 1024
KINDS = ("cdp", "vnc")
HOP_BY_HOP = {"connection", "keep-alive", "proxy-connection"}

_REASONS = {400: "Bad Request", 404: "Not Found", 408: "Request Timeout",
            431: "Request Header Fields Too Large", 502: "Bad Gateway"}


class Reject(Exception):
    """Answer the client with ``status`` and close; nothing reaches a box."""

    def __init__(self, status):
        super().__init__(status)
        self.status = status


def read_head(sock, limit=MAX_HEAD_BYTES):
    """Read up to the blank line ending the request head; return (head, bytes already read past it)."""
    buffer = b""
    while True:
        end = buffer.find(b"\r\n\r\n")
        if end >= 0:
            if end + 4 > limit:
                raise Reject(431)
            return buffer[:end], buffer[end + 4:]
        if len(buffer) > limit:
            raise Reject(431)
        try:
            chunk = sock.recv(CHUNK)
        except socket.timeout:
            raise Reject(408) from None
        if not chunk:
            raise Reject(400)
        buffer += chunk


def parse_head(head):
    """Split a request head into (method, target, version, [(name, value)]); 400 when malformed."""
    lines = head.decode("latin-1").split("\r\n")
    request = lines[0].split(" ")
    if len(request) != 3 or not request[2].startswith("HTTP/1.") or not request[1].startswith("/"):
        raise Reject(400)
    headers = []
    for line in lines[1:]:
        name, colon, value = line.partition(":")
        if not colon or not name or name != name.strip() or " " in name or "\t" in name:
            raise Reject(400)
        headers.append((name, value.strip()))
    return request[0], request[1], request[2], headers


def split_target(target):
    """``/b/<session>/<cap>/<kind>/<rest>`` -> (session, cap, kind, ``/<rest>``); 404 for anything else."""
    parts = target.split("/", 5)
    if len(parts) < 5 or parts[1] != "b" or parts[4] not in KINDS:
        raise Reject(404)
    return parts[2], parts[3], parts[4], "/" + (parts[5] if len(parts) == 6 else "")


def is_upgrade(headers):
    connection = ",".join(v for n, v in headers if n.lower() == "connection")
    tokens = {t.strip().lower() for t in connection.split(",")}
    return "upgrade" in tokens and any(n.lower() == "upgrade" for n, _ in headers)


def upstream_head(method, path, version, headers, port):
    """The head sent to the box: loopback ``Host``; ``Connection: close`` unless upgrading."""
    upgrade = is_upgrade(headers)
    lines = [f"{method} {path} {version}"]
    for name, value in headers:
        lowered = name.lower()
        if lowered == "host" or (not upgrade and lowered in HOP_BY_HOP):
            continue
        lines.append(f"{name}: {value}")
    lines.append(f"Host: 127.0.0.1:{port}")
    if not upgrade:
        lines.append("Connection: close")
    return ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1")


def send_status(sock, status):
    body = _REASONS[status].lower().encode("ascii") + b"\n"
    head = (f"HTTP/1.1 {status} {_REASONS[status]}\r\nContent-Type: text/plain\r\n"
            f"Content-Length: {len(body)}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")
    try:
        sock.sendall(head.encode("ascii") + body)
    except OSError:
        pass


def pipe(a, b, alive, idle_seconds, tick=LEASE_CHECK_SECONDS):
    """Copy bytes both ways until either side closes, ``alive()`` turns False, or nothing moves for ``idle_seconds``.

    ``alive()`` is consulted once per ``tick``, never per chunk, so a busy
    stream costs nothing extra and never waits on the pool.
    """
    with selectors.DefaultSelector() as selector:
        selector.register(a, selectors.EVENT_READ, b)
        selector.register(b, selectors.EVENT_READ, a)
        last = checked = time.monotonic()
        while True:
            ready = selector.select(tick)
            now = time.monotonic()
            if now - checked >= tick or not ready:
                if not alive():
                    return
                checked = now
            if not ready:
                if now - last >= idle_seconds:
                    return
                continue
            for key, _ in ready:
                data = key.fileobj.recv(CHUNK)
                if not data:
                    return
                key.data.sendall(data)
            last = time.monotonic()


class GatewayHandler(socketserver.BaseRequestHandler):
    def handle(self):
        client, server = self.request, self.server
        upstream = None
        try:
            client.settimeout(server.head_timeout)
            head, early = read_head(client)
            method, target, version, headers = parse_head(head)
            session_id, cap, kind, path = split_target(target)
            lease = server.authorize(session_id, cap, kind)
            port = lease.container.cdp_port if kind == "cdp" else lease.container.vnc_port
            try:
                upstream = socket.create_connection(("127.0.0.1", port), timeout=server.connect_timeout)
            except OSError:
                raise Reject(502) from None
            server.track(client, upstream)
            client.settimeout(server.idle_timeout)
            upstream.settimeout(server.idle_timeout)
            upstream.sendall(upstream_head(method, path, version, headers, port) + early)
            pipe(client, upstream, lambda: server.lease_alive(lease), server.idle_timeout)
        except Reject as exc:
            send_status(client, exc.status)
        except OSError:
            pass
        finally:
            server.untrack(client, upstream)
            for sock in (client, upstream):
                if sock is not None:
                    try:
                        sock.close()
                    except OSError:
                        pass


class GatewayServer(socketserver.ThreadingTCPServer):
    """Forwards authorised requests to boxes; ``server_close`` also closes every open tunnel.

    A plain ``ThreadingTCPServer`` rather than ``ThreadingHTTPServer``: the
    handler forwards raw bytes, and HTTPServer's ``server_bind`` would only add
    a reverse DNS lookup.
    """

    daemon_threads = True
    allow_reuse_address = True
    block_on_close = False

    def __init__(self, address, service, head_timeout=HEAD_TIMEOUT_SECONDS,
                 connect_timeout=CONNECT_TIMEOUT_SECONDS, idle_timeout=IDLE_TIMEOUT_SECONDS):
        self.service = service
        self.head_timeout = head_timeout
        self.connect_timeout = connect_timeout
        self.idle_timeout = idle_timeout
        self.closing = False
        self._open = set()
        self._open_lock = threading.Lock()
        if ":" in address[0]:
            self.address_family = socket.AF_INET6
        super().__init__(address, GatewayHandler)

    def authorize(self, session_id, cap, kind):
        """The live lease when ``cap`` is its ``kind`` capability; one 404 for every other case."""
        lease = self.service.lease(session_id) if pool.SESSION_ID_PATTERN.fullmatch(session_id) else None
        live = lease is not None and lease.container is not None and self.lease_alive(lease)
        expected = getattr(lease, f"{kind}_cap", "") if live else ""
        matched = hmac.compare_digest(cap.encode("latin-1"), (expected or "\0" * 43).encode("latin-1"))
        if not (matched and expected):
            raise Reject(404)
        return lease

    def lease_alive(self, lease):
        """Lock-free: the gateway is open, the lease has not ended and has not run past its expiry."""
        return not self.closing and not lease.ended and lease.expires_at > self.service.now()

    def track(self, *socks):
        with self._open_lock:
            self._open.update(socks)

    def untrack(self, *socks):
        with self._open_lock:
            self._open.difference_update(socks)

    def server_close(self):
        self.closing = True
        super().server_close()
        with self._open_lock:
            socks, self._open = list(self._open), set()
        for sock in socks:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


def start_gateway(service, host, port=DEFAULT_GATEWAY_PORT, **timeouts):
    """Bind the gateway on ``host:port``, serve it on a daemon thread, and route ``service``'s documents through it.

    ``host`` must be the advertise IP. Stop with ``server.shutdown(); server.server_close()``.
    """
    server = GatewayServer((pool.require_advertise_host(host).strip("[]"), port), service, **timeouts)
    service.gateway_port = server.server_address[1]
    threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.2},
                     name="browser-pool-gateway", daemon=True).start()
    return server
