"""Session gateway checks with real sockets on port 0 and fake box backends; no Docker.

Run from ``platform/ocean-os``:
``python3 -B -m unittest discover -s ops/browser-pool -p test_gateway.py``
"""

import http.client
from pathlib import Path
import socket
import socketserver
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import gateway  # noqa: E402
import pool_service as pool  # noqa: E402
from test_pool_service import TOKEN, FakeRuntime  # noqa: E402


class FakeBox(socketserver.ThreadingTCPServer):
    """A box port: answers plain HTTP once and closes, or switches protocols and echoes."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(self):
        self.heads = []
        self.bodies = []
        super().__init__(("127.0.0.1", 0), FakeBoxHandler)
        threading.Thread(target=self.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True).start()

    @property
    def port(self):
        return self.server_address[1]

    def stop(self):
        self.shutdown()
        self.server_close()


class FakeBoxHandler(socketserver.BaseRequestHandler):
    def handle(self):
        sock = self.request
        try:
            head, rest = gateway.read_head(sock)
        except gateway.Reject:
            return  # the gateway hung up before sending a head (a refused tunnel)
        text = head.decode("latin-1")
        self.server.heads.append(text)
        if "\r\nUpgrade: websocket" in text:
            sock.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
            if rest:
                sock.sendall(rest)
            while True:
                data = sock.recv(4096)
                if not data or data == b"CLOSE":
                    return
                sock.sendall(data)
        length = 0
        for line in text.split("\r\n")[1:]:
            name, _, value = line.partition(":")
            if name.lower() == "content-length":
                length = int(value)
        while len(rest) < length:
            rest += sock.recv(4096)
        self.server.bodies.append(rest)
        if "\r\nX-Delay: 1" in text:
            time.sleep(0.5)  # answer after the client has half-closed
        body = b'{"ok":true}'
        sock.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: %d\r\n"
                     b"Connection: close\r\n\r\n%s" % (len(body), body))


def recv_until(sock, marker, limit=1 << 16):
    data = b""
    while marker not in data and len(data) < limit:
        chunk = sock.recv(4096)
        if not chunk:
            break
        data += chunk
    return data


class GatewayTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.runtime = FakeRuntime()
        self.service = pool.PoolService(self.runtime, TOKEN, scratch.name)
        self.cdp_box, self.vnc_box = FakeBox(), FakeBox()
        self.addCleanup(self.cdp_box.stop)
        self.addCleanup(self.vnc_box.stop)
        self.lease = self.service.acquire("alpha")
        self.lease.container.cdp_port = self.cdp_box.port
        self.lease.container.vnc_port = self.vnc_box.port
        self.gateway = gateway.start_gateway(self.service, "127.0.0.1", 0, idle_timeout=30)
        self.addCleanup(self.gateway.server_close)
        self.addCleanup(self.gateway.shutdown)
        self.port = self.gateway.server_address[1]

    def prefix(self, kind="cdp", lease=None):
        lease = lease or self.lease
        return f"/b/{lease.session_id}/{getattr(lease, kind + '_cap')}/{kind}"

    def get(self, path, method="GET", body=None, headers=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        self.addCleanup(connection.close)
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        return response.status, response.read()

    def raw(self, data):
        sock = socket.create_connection(("127.0.0.1", self.port), timeout=5)
        self.addCleanup(sock.close)
        sock.sendall(data)
        return sock

    def open_websocket(self, kind="cdp"):
        sock = self.raw((f"GET {self.prefix(kind)}/devtools/browser/fake-alpha HTTP/1.1\r\n"
                         "Host: pool.test:1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                         "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        self.assertIn(b" 101 ", recv_until(sock, b"\r\n\r\n").split(b"\r\n")[0])
        return sock

    def wait_closed(self, sock, seconds=4):
        sock.settimeout(seconds)
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                if sock.recv(4096) == b"":
                    return True
            except (ConnectionResetError, BrokenPipeError):
                return True
        return False

    # Routing and rewriting -----------------------------------------------

    def test_http_is_proxied_with_prefix_stripped_and_host_rewritten(self):
        status, body = self.get(self.prefix("cdp") + "/json/version?x=1", headers={"Host": "pool.test:9"})
        self.assertEqual((status, body), (200, b'{"ok":true}'))
        head = self.cdp_box.heads[-1].split("\r\n")
        self.assertEqual(head[0], "GET /json/version?x=1 HTTP/1.1")
        self.assertIn(f"Host: 127.0.0.1:{self.cdp_box.port}", head)
        self.assertEqual([h for h in head if h.lower().startswith("host:")], [f"Host: 127.0.0.1:{self.cdp_box.port}"])
        self.assertIn("Connection: close", head)
        self.assertEqual(self.vnc_box.heads, [])

    def test_vnc_route_reaches_the_novnc_port(self):
        status, _ = self.get(self.prefix("vnc") + "/vnc.html")
        self.assertEqual(status, 200)
        self.assertEqual(self.vnc_box.heads[-1].split("\r\n")[0], "GET /vnc.html HTTP/1.1")
        self.assertEqual(self.cdp_box.heads, [])

    def test_request_body_is_forwarded(self):
        status, _ = self.get(self.prefix("cdp") + "/json/new", method="PUT", body=b"x" * 5000)
        self.assertEqual(status, 200)
        self.assertEqual(self.cdp_box.bodies[-1], b"x" * 5000)

    def test_websocket_upgrade_echoes_through_the_tunnel(self):
        sock = self.open_websocket()
        for payload in (b"\x81\x05hello", b"\x82" + bytes(range(100))):
            sock.sendall(payload)
            self.assertEqual(recv_until(sock, payload[-3:]), payload)
        head = self.cdp_box.heads[-1].split("\r\n")
        self.assertEqual(head[0], "GET /devtools/browser/fake-alpha HTTP/1.1")
        self.assertIn("Connection: Upgrade", head)
        self.assertIn(f"Host: 127.0.0.1:{self.cdp_box.port}", head)
        self.assertNotIn("Connection: close", head)

    def test_document_links_route_through_the_gateway(self):
        document = self.service.session_document(self.lease, "127.0.0.1")
        cdp_path = document["cdp_ws_url"].removeprefix(f"ws://127.0.0.1:{self.port}")
        self.assertEqual(cdp_path, self.prefix("cdp") + "/devtools/browser/fake-alpha")
        page, _, fragment = document["vnc_url"].removeprefix(f"http://127.0.0.1:{self.port}").partition("#")
        self.assertEqual(page, self.prefix("vnc") + "/vnc.html")
        self.assertIn(f"&path={self.prefix('vnc')[1:]}/websockify&", "&" + fragment + "&")
        self.assertEqual(self.get(page)[0], 200)
        self.assertNotIn(self.lease.cdp_cap, document["vnc_url"] + document["vnc_view_url"])
        self.assertEqual(self.service.list_sessions("127.0.0.1")["sessions"][0]["vnc_view_url"],
                         document["vnc_view_url"])

    # Refusals --------------------------------------------------------------

    def test_bad_capability_and_unknown_session_get_the_same_404(self):
        responses = set()
        for path in (f"/b/alpha/{'x' * 43}/cdp/json", f"/b/ghost/{self.lease.cdp_cap}/cdp/json",
                     f"/b/alpha/{self.lease.vnc_cap}/cdp/json", f"/b/alpha/{self.lease.cdp_cap}/ssh/x",
                     "/json/version", f"/b/a%2Fb/{self.lease.cdp_cap}/cdp/json", "/b/alpha"):
            sock = self.raw(f"GET {path} HTTP/1.1\r\nHost: x\r\n\r\n".encode())
            responses.add(recv_until(sock, b"\n\n"))
        self.assertEqual(len(responses), 1)
        self.assertTrue(responses.pop().startswith(b"HTTP/1.1 404 Not Found\r\n"))
        self.assertEqual(self.cdp_box.heads + self.vnc_box.heads, [])

    def test_released_lease_is_not_reachable(self):
        prefix = self.prefix("cdp")
        self.service.release("alpha")
        self.assertEqual(self.get(prefix + "/json")[0], 404)

    def test_oversized_head_is_rejected_before_any_box_sees_it(self):
        sock = self.raw(f"GET {self.prefix()}/json HTTP/1.1\r\nX-Pad: {'a' * gateway.MAX_HEAD_BYTES}\r\n\r\n".encode())
        self.assertTrue(recv_until(sock, b"\n\n").startswith(b"HTTP/1.1 431 "))
        self.assertEqual(self.cdp_box.heads, [])

    def test_malformed_head_is_400(self):
        for head in (b"GET\r\n\r\n", b"GET /b/x HTTP/2\r\n\r\n", b"GET /x HTTP/1.1\r\nbad header\r\n\r\n",
                     b"GET /x HTTP/1.1\r\nX Y: z\r\n\r\n"):
            self.assertTrue(recv_until(self.raw(head), b"\n\n").startswith(b"HTTP/1.1 400 "), head)

    def test_unreachable_box_is_502(self):
        self.cdp_box.stop()
        self.assertEqual(self.get(self.prefix("cdp") + "/json")[0], 502)

    # Tunnel lifetime -------------------------------------------------------

    def test_releasing_the_lease_closes_an_open_tunnel(self):
        sock = self.open_websocket()
        self.service.release("alpha")
        self.assertTrue(self.wait_closed(sock))

    def test_a_slow_docker_call_in_reconcile_does_not_stall_live_tunnels(self):
        sock = self.open_websocket()
        listing = threading.Event()
        original = self.runtime.list_containers

        def slow_list():
            listing.set()
            time.sleep(2)
            return original()

        with patch.object(self.runtime, "list_containers", side_effect=slow_list):
            sweep = threading.Thread(target=self.service.reconcile, daemon=True)
            sweep.start()
            self.assertTrue(listing.wait(5))
            started = time.monotonic()
            sock.sendall(b"\x81\x04ping")
            self.assertEqual(recv_until(sock, b"ping"), b"\x81\x04ping")
            self.assertLess(time.monotonic() - started, 0.5)
            sweep.join(5)

    def test_an_expired_lease_closes_its_tunnel_before_any_sweep(self):
        sock = self.open_websocket()
        self.lease.expires_at = time.time() - 1  # no sweep runs in this test
        self.assertTrue(self.wait_closed(sock))
        self.assertEqual(self.get(self.prefix("cdp") + "/json")[0], 404)

    # Bounds and framing (S1, nits) ----------------------------------------------

    def small_gateway(self, **kwargs):
        server = gateway.start_gateway(self.service, "127.0.0.1", 0, **kwargs)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server.server_address[1]

    def test_a_trickled_head_is_408_at_the_total_deadline(self):
        port = self.small_gateway(head_timeout=0.6)
        sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.addCleanup(sock.close)
        started, reply = time.monotonic(), b""
        for byte in f"GET {self.prefix()}/json HTTP/1.1\r\nX-Slow: ".encode() + b"y" * 40:
            try:
                sock.sendall(bytes([byte]))
            except OSError:
                break
            time.sleep(0.05)  # every recv gets a byte long before a per-recv timeout would fire
            if time.monotonic() - started > 3:
                break
        sock.settimeout(3)
        try:
            reply = recv_until(sock, b"\r\n\r\n")
        except OSError:
            pass
        self.assertTrue(reply.startswith(b"HTTP/1.1 408 "), reply)
        self.assertLess(time.monotonic() - started, 3)
        self.assertEqual(self.cdp_box.heads, [])

    def test_bare_cr_or_lf_in_the_head_is_400(self):
        for bad in ("X-A: 1\nHost: evil", "X-A: 1\rHost: evil"):
            with self.subTest(bad=bad):
                sock = self.raw(f"GET {self.prefix()}/json HTTP/1.1\r\n{bad}\r\n\r\n".encode())
                self.assertTrue(recv_until(sock, b"\r\n\r\n").startswith(b"HTTP/1.1 400 "))
        self.assertEqual(self.cdp_box.heads, [])

    def test_connections_past_the_cap_get_503(self):
        port = self.small_gateway(max_connections=2)
        held = [socket.create_connection(("127.0.0.1", port), timeout=5) for _ in range(2)]
        for sock in held:
            self.addCleanup(sock.close)
        time.sleep(0.2)
        extra = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.addCleanup(extra.close)
        self.assertTrue(recv_until(extra, b"\r\n\r\n").startswith(b"HTTP/1.1 503 "))
        held[0].close()
        time.sleep(0.3)
        sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        self.addCleanup(sock.close)
        sock.sendall(f"GET {self.prefix()}/json HTTP/1.1\r\nHost: x\r\n\r\n".encode())
        self.assertIn(b" 200 ", recv_until(sock, b"\r\n\r\n"))

    def connect(self, port, source="127.0.0.1"):
        sock = socket.create_connection(("127.0.0.1", port), timeout=5, source_address=(source, 0))
        self.addCleanup(sock.close)
        return sock

    def valid_request(self):
        return f"GET {self.prefix()}/json HTTP/1.1\r\nHost: x\r\n\r\n".encode()

    def test_one_address_with_many_unproven_connections_gets_503_while_another_connects(self):
        port = self.small_gateway(max_unproven_per_address=2)
        held = [self.connect(port) for _ in range(2)]  # connected, never show a capability
        time.sleep(0.2)
        extra = self.connect(port)
        self.assertTrue(recv_until(extra, b"\r\n\r\n").startswith(b"HTTP/1.1 503 "))
        try:
            other = self.connect(port, source="127.0.0.2")  # a second address still connects
        except OSError:
            self.skipTest("no 127.0.0.2 loopback alias here; the counting test below covers it")
        other.sendall(self.valid_request())
        self.assertIn(b" 200 ", recv_until(other, b"\r\n\r\n"))
        self.assertEqual(len(held), 2)

    def test_unproven_limit_counts_each_address_on_its_own(self):
        server = gateway.GatewayServer(("127.0.0.1", 0), self.service, max_unproven_per_address=1)
        self.addCleanup(server.server_close)
        first, second = object(), object()
        self.assertTrue(server.admit_unproven(first, "10.0.0.1"))
        self.assertFalse(server.admit_unproven(second, "10.0.0.1"))
        self.assertTrue(server.admit_unproven(second, "10.0.0.2"))
        server.settle_unproven(first)
        self.assertTrue(server.admit_unproven(object(), "10.0.0.1"))
        server.settle_unproven(second)
        server.settle_unproven(second)  # settling twice is harmless
        self.assertTrue(server.admit_unproven(object(), "10.0.0.2"))

    def test_many_valid_connections_from_one_address_still_work(self):
        port = self.small_gateway(max_unproven_per_address=1)
        socks = []
        for _ in range(4):
            sock = self.connect(port)
            sock.sendall((f"GET {self.prefix()}/devtools/browser/fake-alpha HTTP/1.1\r\n"
                          "Host: pool.test:1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                          "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
            self.assertIn(b" 101 ", recv_until(sock, b"\r\n\r\n").split(b"\r\n")[0])
            socks.append(sock)
        for sock in socks:
            sock.sendall(b"\x81\x02ok")
            self.assertEqual(recv_until(sock, b"ok"), b"\x81\x02ok")

    def test_closed_unproven_connections_free_their_place(self):
        port = self.small_gateway(max_unproven_per_address=2)
        held = [self.connect(port) for _ in range(2)]
        time.sleep(0.2)
        self.assertTrue(recv_until(self.connect(port), b"\r\n\r\n").startswith(b"HTTP/1.1 503 "))
        held[0].close()
        deadline = time.monotonic() + 3
        while True:
            sock = self.connect(port)
            try:
                sock.sendall(self.valid_request())
            except OSError:
                pass
            reply = recv_until(sock, b"\r\n\r\n")
            if reply.startswith(b"HTTP/1.1 200 "):
                break
            self.assertLess(time.monotonic(), deadline, reply)
            time.sleep(0.05)

    def test_a_client_half_close_still_gets_the_reply(self):
        sock = self.raw(f"POST {self.prefix()}/json HTTP/1.1\r\nHost: x\r\nX-Delay: 1\r\n"
                        f"Content-Length: 5\r\n\r\nhello".encode())
        sock.shutdown(socket.SHUT_WR)
        reply = recv_until(sock, b'{"ok":true}')
        self.assertTrue(reply.startswith(b"HTTP/1.1 200 "), reply)
        self.assertTrue(reply.endswith(b'{"ok":true}'))
        self.assertEqual(self.cdp_box.bodies, [b"hello"])

    def test_a_lease_that_ends_while_connecting_sends_nothing_to_the_port(self):
        real = socket.create_connection

        def connect_then_release(address, *args, **kwargs):
            sock = real(address, *args, **kwargs)
            if address[1] == self.cdp_box.port:  # the gateway's upstream connect, not the test client's
                self.service.release("alpha")  # the port may now be handed to a newer box
            return sock

        with patch.object(gateway.socket, "create_connection", side_effect=connect_then_release):
            status, _ = self.get(self.prefix() + "/json")
        self.assertEqual(status, 404)
        self.assertIsNone(self.service.lease("alpha"))
        time.sleep(0.2)
        self.assertEqual(self.cdp_box.heads, [])
        self.assertEqual(self.runtime.removed, ["alpha"])

    def test_box_closing_closes_the_client_side(self):
        sock = self.open_websocket()
        sock.sendall(b"CLOSE")
        self.assertTrue(self.wait_closed(sock))

    def test_idle_tunnel_is_closed(self):
        self.gateway.idle_timeout = 0.5
        sock = self.open_websocket()
        self.assertTrue(self.wait_closed(sock))

    def test_server_close_closes_open_tunnels_and_threads_end(self):
        def handlers():
            return [t for t in threading.enumerate() if "process_request_thread" in t.name]

        sockets = [self.open_websocket() for _ in range(3)]
        self.assertGreaterEqual(len(handlers()), 6)  # a gateway and a box thread per tunnel
        self.gateway.shutdown()
        self.gateway.server_close()
        for sock in sockets:
            self.assertTrue(self.wait_closed(sock))
        deadline = time.monotonic() + 5
        while handlers() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertEqual(handlers(), [])


class CapabilityTests(unittest.TestCase):
    def test_caps_are_random_per_kind_and_lease_and_hidden_from_repr(self):
        with tempfile.TemporaryDirectory() as root:
            service = pool.PoolService(FakeRuntime(), TOKEN, root)
            alpha, beta = service.acquire("alpha"), service.acquire("beta")
        caps = {alpha.cdp_cap, alpha.vnc_cap, beta.cdp_cap, beta.vnc_cap}
        self.assertEqual(len(caps), 4)
        for cap in caps:
            self.assertGreaterEqual(len(cap), 43)
            self.assertNotIn(cap, repr(alpha) + repr(beta))

    def test_without_a_gateway_documents_keep_direct_links(self):
        with tempfile.TemporaryDirectory() as root:
            service = pool.PoolService(FakeRuntime(), TOKEN, root)
            lease = service.acquire("alpha")
        document = service.session_document(lease, "127.0.0.1")
        self.assertEqual(document["cdp_ws_url"], "ws://127.0.0.1:40001/devtools/browser/fake-alpha")
        self.assertNotIn("/b/", document["vnc_url"])

    def test_start_gateway_refuses_a_hostname(self):
        with tempfile.TemporaryDirectory() as root:
            service = pool.PoolService(FakeRuntime(), TOKEN, root)
        with self.assertRaises(pool.PoolError):
            gateway.start_gateway(service, "pool.example.internal", 0)
        self.assertIsNone(service.gateway_port)


if __name__ == "__main__":
    unittest.main()
