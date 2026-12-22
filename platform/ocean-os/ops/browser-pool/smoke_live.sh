#!/usr/bin/env bash
# Live smoke test for a running browser pool. Run it on the pool host (it calls
# the docker CLI for the box it leases). It leases one session and checks:
#   1. CDP works through the session gateway (Browser.getVersion, a page loads),
#      and the box reaches the internet: an https:// page loads by name (DNS + 443);
#   2. the view-only VNC password cannot type or click, while the control
#      password can (a positive control, so "no input seen" is meaningful);
#   3. the box cannot reach the pool host: the pool's /health says isolation
#      is ok, and from inside the box TCP connects to the Lima host gateway
#      (the box's own published CDP port), the API port and the gateway port
#      all fail;
#   4. the box's root filesystem is mounted read-only (Docker says so, /proc/mounts
#      says so, and even root cannot write to /), it has no IPv6 address, and it
#      stays well under its task limit;
#   5. after release no container, volume or network of the session is left.
#
# Usage:
#   OCEAN_BROWSER_POOL_URL=http://<advertise-ip>:8765 \
#   OCEAN_BROWSER_POOL_TOKEN=... \
#   [DOCKER="docker --context colima-ocean-browsers"] [LIMA_HOST_GATEWAY=192.168.5.2] \
#   [SMOKE_INTERNET_URL=https://example.com/] \
#   ops/browser-pool/smoke_live.sh
# Exit 0 = every check passed; non-zero = the first failed check is printed.
# Std-lib Python only (RFB, WebSocket and DES are implemented inline).

set -euo pipefail

: "${OCEAN_BROWSER_POOL_URL:?set OCEAN_BROWSER_POOL_URL, e.g. http://100.64.0.7:8765}"
: "${OCEAN_BROWSER_POOL_TOKEN:?set OCEAN_BROWSER_POOL_TOKEN}"
export OCEAN_BROWSER_POOL_URL OCEAN_BROWSER_POOL_TOKEN
export DOCKER="${DOCKER:-docker}"
export LIMA_HOST_GATEWAY="${LIMA_HOST_GATEWAY:-192.168.5.2}"
export SMOKE_INTERNET_URL="${SMOKE_INTERNET_URL:-https://example.com/}"

exec python3 -I - <<'PY'
import base64
import json
import os
import secrets
import shlex
import socket
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

POOL = os.environ["OCEAN_BROWSER_POOL_URL"].rstrip("/")
TOKEN = os.environ.pop("OCEAN_BROWSER_POOL_TOKEN")
DOCKER = shlex.split(os.environ["DOCKER"])
LIMA = os.environ["LIMA_HOST_GATEWAY"]
INTERNET_URL = os.environ["SMOKE_INTERNET_URL"]
SESSION_LABEL = "ocean.browser-pool.session"
PIDS_LIMIT = 512


def step(message):
    print(f"smoke: {message}", flush=True)


class Failed(Exception):
    pass


def check(condition, message):
    if not condition:
        raise Failed(message)


# --- pool API ----------------------------------------------------------------

def api(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(POOL + path, data=data, method=method, headers={
        "Authorization": f"Bearer {TOKEN}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=150) as response:
            return response.status, json.loads(response.read() or b"null")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"null")


def docker(*args, check_ok=True):
    result = subprocess.run([*DOCKER, *args], capture_output=True, text=True, timeout=60)
    if check_ok and result.returncode != 0:
        raise Failed(f"docker {' '.join(args[:2])} failed: {result.stderr.strip()[:200]}")
    return result


# --- minimal WebSocket client (RFC 6455, client side) --------------------------

class WebSocket:
    def __init__(self, url, protocol=None, timeout=15):
        parts = urllib.parse.urlsplit(url)
        check(parts.scheme == "ws", f"expected a ws:// URL, got {parts.scheme}")
        self.sock = socket.create_connection((parts.hostname, parts.port or 80), timeout=timeout)
        path = (parts.path or "/") + (f"?{parts.query}" if parts.query else "")
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        head = (f"GET {path} HTTP/1.1\r\nHost: {parts.netloc}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n")
        if protocol:
            head += f"Sec-WebSocket-Protocol: {protocol}\r\n"
        self.sock.sendall((head + "\r\n").encode())
        reply = b""
        while b"\r\n\r\n" not in reply:
            chunk = self.sock.recv(4096)
            check(chunk, "websocket handshake: connection closed")
            reply += chunk
        status, _, self.pending = reply.partition(b"\r\n\r\n")
        check(b" 101 " in status.split(b"\r\n")[0], f"websocket handshake refused: {status[:80]!r}")
        self.stream = b""

    def _read(self, n):
        while len(self.pending) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise Failed("websocket closed by peer")
            self.pending += chunk
        data, self.pending = self.pending[:n], self.pending[n:]
        return data

    def send(self, payload, opcode=2):
        mask = secrets.token_bytes(4)
        n = len(payload)
        header = bytes([0x80 | opcode])
        if n < 126:
            header += bytes([0x80 | n])
        elif n < 65536:
            header += bytes([0x80 | 126]) + struct.pack(">H", n)
        else:
            header += bytes([0x80 | 127]) + struct.pack(">Q", n)
        self.sock.sendall(header + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))

    def message(self):
        """The next complete data message (bytes); answers pings, raises on close."""
        parts = []
        while True:
            b1, b2 = self._read(2)
            opcode, n = b1 & 0x0F, b2 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._read(8))[0]
            mask = self._read(4) if b2 & 0x80 else None
            payload = self._read(n)
            if mask:
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
            if opcode == 8:
                raise Failed(f"websocket closed: {payload[2:].decode(errors='replace')}")
            if opcode == 9:
                self.send(payload, opcode=10)
                continue
            if opcode == 10:
                continue
            parts.append(payload)
            if b1 & 0x80:
                return b"".join(parts)

    def recv_exact(self, n):
        """``n`` bytes of the binary stream carried in data messages (for RFB)."""
        while len(self.stream) < n:
            self.stream += self.message()
        data, self.stream = self.stream[:n], self.stream[n:]
        return data

    def close(self):
        try:
            self.send(b"\x03\xe8", opcode=8)
        except OSError:
            pass
        self.sock.close()


# --- CDP over the gateway --------------------------------------------------------

class CDP:
    def __init__(self, url):
        self.ws = WebSocket(url)
        self.next_id = 0

    def call(self, method, params=None, session=None):
        self.next_id += 1
        message = {"id": self.next_id, "method": method, "params": params or {}}
        if session:
            message["sessionId"] = session
        self.ws.send(json.dumps(message).encode(), opcode=1)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            reply = json.loads(self.ws.message())
            if reply.get("id") == self.next_id:
                check("error" not in reply, f"CDP {method}: {reply.get('error')}")
                return reply["result"]
        raise Failed(f"CDP {method}: no reply")

    def evaluate(self, session, expression):
        result = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True}, session)
        return result["result"].get("value")


# --- DES (for RFB VNC authentication), checked against a published vector ------

_PC1 = [57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36,
        63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 28, 20, 12, 4]
_PC2 = [14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2,
        41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32]
_SHIFTS = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1]
_IP = [58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
       64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
       61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7]
_FP = [40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
       37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
       34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25]
_E = [32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17,
      16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1]
_P = [16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9,
      19, 13, 30, 6, 22, 11, 4, 25]
_S = [
    [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
     4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5,
     0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
     13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
     10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
     4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
     9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
     1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
     7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
]


def _permute(value, table, width):
    out = 0
    for position in table:
        out = (out << 1) | ((value >> (width - position)) & 1)
    return out


def des_encrypt_block(key, block):
    k = _permute(int.from_bytes(key, "big"), _PC1, 64)
    c, d = k >> 28, k & 0x0FFFFFFF
    subkeys = []
    for shift in _SHIFTS:
        c = ((c << shift) | (c >> (28 - shift))) & 0x0FFFFFFF
        d = ((d << shift) | (d >> (28 - shift))) & 0x0FFFFFFF
        subkeys.append(_permute((c << 28) | d, _PC2, 56))
    v = _permute(int.from_bytes(block, "big"), _IP, 64)
    left, right = v >> 32, v & 0xFFFFFFFF
    for subkey in subkeys:
        x = _permute(right, _E, 32) ^ subkey
        s = 0
        for i in range(8):
            six = (x >> (42 - 6 * i)) & 0x3F
            s = (s << 4) | _S[i][(((six & 0x20) >> 4) | (six & 1)) * 16 + ((six >> 1) & 0x0F)]
        left, right = right, left ^ _permute(s, _P, 32)
    return _permute((right << 32) | left, _FP, 64).to_bytes(8, "big")


def vnc_response(password, challenge):
    """RFB VNC authentication: DES-ECB of the challenge under the bit-reversed 8-byte password."""
    key = bytes(int(f"{b:08b}"[::-1], 2) for b in password.encode("latin-1")[:8].ljust(8, b"\0"))
    return des_encrypt_block(key, challenge[:8]) + des_encrypt_block(key, challenge[8:16])


assert des_encrypt_block(bytes.fromhex("133457799BBCDFF1"), bytes.fromhex("0123456789ABCDEF")) \
    == bytes.fromhex("85E813540F0AB405"), "DES self-test failed"


# --- RFB client: authenticate, then send input ----------------------------------

def rfb_send_input(ws_url, password, x, y):
    """Authenticate with ``password`` and click at (x, y), then type 'zz'. Returns once sent."""
    ws = WebSocket(ws_url, protocol="binary")
    try:
        version = ws.recv_exact(12)
        check(version.startswith(b"RFB 003."), f"not an RFB server: {version!r}")
        ws.send(b"RFB 003.008\n")
        count = ws.recv_exact(1)[0]
        check(count > 0, "RFB server refused the connection")
        types = ws.recv_exact(count)
        check(2 in types, f"VNC authentication not offered: {list(types)}")
        ws.send(bytes([2]))
        ws.send(vnc_response(password, ws.recv_exact(16)))
        check(struct.unpack(">I", ws.recv_exact(4))[0] == 0, "VNC authentication failed")
        ws.send(bytes([1]))  # ClientInit, shared
        _w, _h = struct.unpack(">HH", ws.recv_exact(4))
        ws.recv_exact(16)
        ws.recv_exact(struct.unpack(">I", ws.recv_exact(4))[0])
        for mask in (0, 1, 0):  # move, press, release
            ws.send(struct.pack(">BBHH", 5, mask, x, y))
            time.sleep(0.1)
        for keysym in (0x7A, 0x7A):  # 'z'
            ws.send(struct.pack(">BBHI", 4, 1, 0, keysym))
            ws.send(struct.pack(">BBHI", 4, 0, 0, keysym))
            time.sleep(0.1)
        time.sleep(1.0)
    finally:
        ws.close()


def novnc_websocket(vnc_url):
    """The ws:// URL noVNC would open for a lease's vnc_url, and the password in its fragment."""
    parts = urllib.parse.urlsplit(vnc_url)
    fragment = dict(urllib.parse.parse_qsl(parts.fragment))
    return f"ws://{parts.netloc}/{fragment.get('path', 'websockify')}", fragment["password"]


PAGE = ("data:text/html,<input id=i style='position:fixed;left:0;top:0;width:100vw;height:100vh'>"
        "<script>window.ev=0;['keydown','mousedown','mousemove','input'].forEach("
        "t=>addEventListener(t,()=>window.ev++,true))</script>")


def refuse_loopback_pool_url():
    """From inside a box a loopback API address is the box itself, so the isolation check would prove nothing."""
    import ipaddress
    host = urllib.parse.urlsplit(POOL).hostname or ""
    try:
        loopback = host == "localhost" or ipaddress.ip_address(host).is_loopback
    except ValueError:
        loopback = False
    check(not loopback, "OCEAN_BROWSER_POOL_URL must be the advertise address, not loopback")


def main():
    refuse_loopback_pool_url()
    session_id = f"smoke-{secrets.token_hex(4)}"
    status, health = api("GET", "/health")
    check(status == 200, f"/health returned {status}")
    step(f"pool health: status={health.get('status')} isolation={health.get('isolation')}")
    check(health.get("isolation") == "ok", f"pool isolation is not ok: {health.get('isolation_detail')}")
    status, doc = api("POST", "/sessions", {"session_id": session_id})
    check(status == 201, f"POST /sessions returned {status}: {doc}")
    step(f"leased {session_id}")
    container = None
    try:
        listed = docker("ps", "--filter", f"label={SESSION_LABEL}={session_id}", "--format", "{{.ID}}").stdout.split()
        check(len(listed) == 1, f"expected one container for the session, found {len(listed)}")
        container = listed[0]

        # 1. CDP through the gateway.
        cdp = CDP(doc["cdp_ws_url"])
        version = cdp.call("Browser.getVersion")
        step(f"CDP ok through {urllib.parse.urlsplit(doc['cdp_ws_url']).netloc}: {version.get('product')}")
        pages = [t for t in cdp.call("Target.getTargets")["targetInfos"] if t["type"] == "page"]
        check(pages, "no page target")
        page = cdp.call("Target.attachToTarget", {"targetId": pages[0]["targetId"], "flatten": True})["sessionId"]
        cdp.call("Page.enable", session=page)
        cdp.call("Page.navigate", {"url": PAGE}, session=page)
        deadline = time.monotonic() + 10
        while cdp.evaluate(page, "typeof window.ev") != "number":
            check(time.monotonic() < deadline, "test page never loaded")
            time.sleep(0.2)
        cdp.call("Page.bringToFront", session=page)
        cdp.evaluate(page, "document.getElementById('i').focus(); window.ev = 0")

        # 2. View-only VNC ignores input; control VNC does not (positive control).
        view_ws, view_password = novnc_websocket(doc["vnc_view_url"])
        rfb_send_input(view_ws, view_password, 200, 200)
        seen = cdp.evaluate(page, "window.ev + '|' + document.getElementById('i').value")
        check(seen == "0|", f"view-only VNC input reached the page: events|value = {seen}")
        step("view-only VNC: input ignored")
        control_ws, control_password = novnc_websocket(doc["vnc_url"])
        rfb_send_input(control_ws, control_password, 200, 200)
        seen = cdp.evaluate(page, "window.ev + '|' + document.getElementById('i').value")
        check(seen.split("|")[0] != "0" and seen.endswith("zz"),
              f"control VNC input did not reach the page (the view-only check proves nothing): {seen}")
        step(f"control VNC: input arrives ({seen})")

        # 1b. Positive egress control: a real page by name over https (DNS through the VM firewall + TCP 443).
        navigated = cdp.call("Page.navigate", {"url": INTERNET_URL}, session=page)
        check(not navigated.get("errorText"), f"the box cannot load {INTERNET_URL}: {navigated.get('errorText')}")
        deadline = time.monotonic() + 20
        while cdp.evaluate(page, "document.readyState") != "complete":
            check(time.monotonic() < deadline, f"{INTERNET_URL} never finished loading")
            time.sleep(0.5)
        landed = cdp.evaluate(page, "location.protocol + '//' + location.host")
        check(landed == "https://" + urllib.parse.urlsplit(INTERNET_URL).netloc,
              f"the box did not reach {INTERNET_URL} (landed on {landed})")
        step(f"internet ok: loaded {INTERNET_URL}")
        cdp.ws.close()

        # 3. Isolation from inside the box: every one of these must fail to connect.
        inspect = json.loads(docker("inspect", container).stdout)[0]
        cdp_host_port = inspect["NetworkSettings"]["Ports"]["9222/tcp"][0]["HostPort"]
        pool = urllib.parse.urlsplit(POOL)
        gateway = urllib.parse.urlsplit(doc["cdp_ws_url"])
        targets = [f"{LIMA}:{cdp_host_port}", f"{pool.hostname}:{pool.port}"]
        if gateway.port != int(cdp_host_port):
            targets.append(f"{gateway.hostname}:{gateway.port}")
        probe = ("import socket,sys\n"
                 "for t in sys.argv[1:]:\n"
                 "    h,_,p=t.rpartition(':')\n"
                 "    try:\n"
                 "        socket.create_connection((h.strip('[]'),int(p)),timeout=3).close(); print('OPEN',t)\n"
                 "    except OSError as e: print('blocked',t,type(e).__name__)\n")
        out = docker("exec", container, "python3", "-c", probe, *targets).stdout
        for line in out.splitlines():
            step(f"from the box: {line}")
        check("OPEN" not in out, "the box can reach the pool host (B1 isolation is broken)")

        # 4. Hardening holds at runtime. The write runs as root, which owns / and needs no capability to write
        # there, so only a read-only mount can stop it (as uid 1000 it would fail either way).
        check(inspect["HostConfig"].get("ReadonlyRootfs") is True, "Docker reports a writable root (no --read-only)")
        root_options = docker("exec", container, "awk", '$2 == "/" { print $4 }', "/proc/mounts").stdout.split()
        check(root_options and root_options[-1].split(",")[0] == "ro", f"/ is not mounted ro: {root_options}")
        touched = docker("exec", "--user", "0", container, "sh", "-c", "touch /smoke-rootfs-write", check_ok=False)
        if touched.returncode == 0:
            docker("exec", "--user", "0", container, "rm", "-f", "/smoke-rootfs-write", check_ok=False)
        check(touched.returncode != 0, "root could write to / inside the box (the read-only root is not in effect)")
        inet6 = docker("exec", container, "cat", "/proc/net/if_inet6", check_ok=False).stdout.split("\n")
        v6 = [line.split()[-1] for line in inet6 if line.strip() and line.split()[-1] != "lo"]
        check(not v6, f"the box has IPv6 addresses on {sorted(set(v6))}: the IPv4 egress rules do not cover them")
        pids = int(docker("exec", container, "cat", "/sys/fs/cgroup/pids.current").stdout.strip())
        step(f"read-only root ok; tasks {pids}/{PIDS_LIMIT}")
        check(pids < PIDS_LIMIT * 0.8, f"{pids} tasks is close to the {PIDS_LIMIT} limit: raise PIDS_LIMIT")
    finally:
        status, _ = api("DELETE", f"/sessions/{session_id}")
        step(f"released {session_id} ({status})")

    # 5. Nothing of the session is left.
    deadline = time.monotonic() + 30
    while True:
        left = {kind: docker(*cmd, "--filter", f"label={SESSION_LABEL}={session_id}", "-q").stdout.split()
                for kind, cmd in (("containers", ("ps", "--all")), ("volumes", ("volume", "ls")),
                                  ("networks", ("network", "ls")))}
        if not any(left.values()):
            break
        check(time.monotonic() < deadline, f"left behind after release: {left}")
        time.sleep(1)
    check(status == 200, f"DELETE returned {status}")
    step("no container, volume or network left")
    step("PASS")


try:
    main()
except Failed as exc:
    print(f"smoke: FAIL: {exc}", file=sys.stderr, flush=True)
    sys.exit(1)
PY
