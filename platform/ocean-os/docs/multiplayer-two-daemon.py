#!/usr/bin/env python3
"""Disposable two-daemon mTLS smoke; never installs or operates supervision."""
import argparse
from contextlib import contextmanager
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import ssl
import subprocess
import tempfile
import time

COMPONENT = Path(__file__).resolve().parents[1]
ROOM_PATH = "/v1/rooms/persistent/acceptance/replication/transcript"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def openssl(*args):
    return subprocess.check_output(["openssl", *map(str, args)], stderr=subprocess.DEVNULL)


def certificates(root, ip):
    """One disposable CA, two independently generated dual-purpose node keys."""
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256",
            "-days", "1", "-subj", "/CN=Ocean acceptance CA",
            "-keyout", root / "ca.key", "-out", root / "ca.pem")
    pins = []
    for name in ("a", "b"):
        node = root / name
        node.mkdir(mode=0o700)
        shutil.copyfile(root / "ca.pem", node / "ca.pem")
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-sha256",
                "-subj", f"/CN=acceptance-{name}", "-keyout", node / "node.key",
                "-out", node / "node.csr")
        (node / "extensions").write_text(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
            f"extendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=IP:{ip}\n")
        openssl("x509", "-req", "-in", node / "node.csr", "-CA", root / "ca.pem",
                "-CAkey", root / "ca.key", "-set_serial", str(len(pins) + 1),
                "-days", "1", "-sha256", "-extfile", node / "extensions",
                "-out", node / "node.pem")
        (node / "node.key").chmod(0o600)
        pins.append(hashlib.sha256(openssl("x509", "-in", node / "node.pem",
                                          "-outform", "DER")).hexdigest())
    require(pins[0] != pins[1], "node certificates must differ")
    return pins


def tls_get(host, port, ca, pin, cert=None, key=None, headers=None):
    """Validate CA, IP SAN and exact enrolled pin before sending HTTP bytes."""
    context = ssl.create_default_context(cafile=str(ca))
    if cert:
        context.load_cert_chain(str(cert), str(key))
    with socket.create_connection((host, port), timeout=5) as tcp:
        with context.wrap_socket(tcp, server_hostname=host) as stream:
            observed = hashlib.sha256(stream.getpeercert(binary_form=True)).hexdigest()
            require(observed == pin, "server certificate pin mismatch")
            authority = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
            request = f"GET {ROOM_PATH} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n"
            for name, value in (headers or {}).items():
                request += f"{name}: {value}\r\n"
            stream.sendall((request + "\r\n").encode("ascii"))
            response = http.client.HTTPResponse(stream)
            response.begin()
            return response.status


def http_get(port, path):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        body = response.read()
        return response.status, body
    finally:
        connection.close()


def child_environment(node, api_port, room_ip, room_port):
    # Do not inherit provider keys, auth paths, proxy settings, plugins or live config.
    env = {"PATH": os.environ.get("PATH", os.defpath), "HOME": str(node),
           "TMPDIR": str(node), "XDG_CONFIG_HOME": str(node / "xdg"),
           "OCEAN_CONFIG_DIR": str(node / "config"),
           "OCEAN_AUTH_FILE": str(node / "auth.json"),
           "OCEAN_CODEX_AUTH_FILE": str(node / "codex-auth.json"),
           "OCEAN_DB_PATH": str(node / "rooms.db"),
           "OCEAN_TITLES_DB_PATH": str(node / "titles.db"),
           "OCEAN_BIND": f"127.0.0.1:{api_port}",
           "OCEAN_ROOM_BIND": f"{room_ip}:{room_port}",
           "OCEAN_ROOM_TLS_DIR": str(node), "OCEAN_YOLO": "0",
           "OCEAN_UNSUPERVISED": "1", "OCEAN_MODEL": "openai/gpt-4o"}
    # An explicitly selected LocalAPI socket is not a provider credential.
    if "OCEAN_TAILSCALE_SOCKET" in os.environ:
        env["OCEAN_TAILSCALE_SOCKET"] = os.environ["OCEAN_TAILSCALE_SOCKET"]
    return env


@contextmanager
def children():
    owned = []
    try:
        yield owned
    finally:
        # Popen handles only: no pid files, name-based kills, launchd or process groups.
        for child in owned:
            if child.poll() is None:
                child.terminate()
        for child in owned:
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)


def wait_health(child, port, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        require(child.poll() is None, "candidate daemon exited before readiness")
        try:
            if http_get(port, "/health")[0] == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.2)
    raise RuntimeError("candidate daemon health timeout")


def local_ip():
    cli = next((p for p in ("/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale",
                           shutil.which("tailscale")) if p and Path(p).is_file()), None)
    require(cli, "Tailscale CLI unavailable; supply --room-ip with an assigned local IPv4")
    status = json.loads(subprocess.check_output([cli, "status", "--json"], timeout=15))
    require(status.get("BackendState") == "Running", "Tailscale must be running")
    return next(ip for ip in status["Self"]["TailscaleIPs"] if ipaddress.ip_address(ip).version == 4)


def build_candidate():
    output = subprocess.check_output(
        ["cargo", "build", "--locked", "-p", "ocean-daemon", "--message-format=json"],
        cwd=COMPONENT, text=True)
    artifacts = [json.loads(line) for line in output.splitlines() if line.strip()]
    binaries = [Path(item["executable"]) for item in artifacts
                if item.get("reason") == "compiler-artifact"
                and item.get("target", {}).get("name") == "ocean-daemon"
                and "bin" in item.get("target", {}).get("kind", [])
                and item.get("executable")]
    require(len(binaries) == 1, "Cargo did not report exactly one candidate daemon executable")
    return binaries[0]


def final_health(owned, ports):
    for index, child in enumerate(owned):
        require(child.poll() is None, "candidate exited before final health check")
        require(http_get(ports[2 * index], "/health")[0] == 200, "candidate lost health after probes")
    require(all(child.poll() is None for child in owned), "candidate exited during final health checks")


def smoke(ip, timeout):
    binary = build_candidate()
    with tempfile.TemporaryDirectory(prefix="ocean-two-daemon-") as temporary:
        root = Path(temporary)
        root.chmod(0o700)
        pins = certificates(root, ip)
        # Reserve all ports together. The daemon cannot inherit these sockets;
        # any bind race fails the run rather than retrying against another service.
        reservations = []
        try:
            for address in ("127.0.0.1", ip, "127.0.0.1", ip):
                sock = socket.socket()
                reservations.append(sock)
                sock.bind((address, 0))
            ports = [sock.getsockname()[1] for sock in reservations]
        finally:
            for sock in reservations:
                sock.close()
        with children() as owned:
            try:
                for index, name in enumerate(("a", "b")):
                    node = root / name
                    with (node / "daemon.log").open("wb") as log:
                        owned.append(subprocess.Popen(
                            [str(binary)], cwd=node, stdout=log, stderr=subprocess.STDOUT,
                            env=child_environment(node, ports[2 * index], ip, ports[2 * index + 1])))
                for index, child in enumerate(owned):
                    wait_health(child, ports[2 * index], timeout)
                    require(http_get(ports[2 * index], ROOM_PATH)[0] == 401,
                            "unauthenticated loopback room access was not rejected")
                for index, name in enumerate(("a", "b")):
                    peer = root / ("b" if name == "a" else "a")
                    args = (ip, ports[2 * index + 1], root / "ca.pem", pins[index])
                    try:
                        tls_get(*args)
                    except (ssl.SSLError, ConnectionError, http.client.HTTPException):
                        pass  # Missing client certificate must fail TLS, not merely return 401.
                    else:
                        raise RuntimeError("room listener accepted a certificate-less HTTP request")
                    require(tls_get(*args, peer / "node.pem", peer / "node.key") == 401,
                            "same-machine certificate-bearing request must remain denied")
                    require(tls_get(*args, peer / "node.pem", peer / "node.key",
                                    {"X-Forwarded-For": "100.100.100.100",
                                     "X-Ocean-Node-Key": "nodekey:forged"}) == 401,
                            "forwarded headers must not bypass room denial")
                    require(owned[index].poll() is None, "candidate exited during probes")
                    for db in ("rooms.db", "titles.db"):
                        require((root / name / db).is_file(), f"missing isolated {name}/{db}")
                    print(f"{name}: health=200 room=401 mTLS-required server-pin={pins[index]}")
            except BaseException:
                for name in ("a", "b"):
                    log = root / name / "daemon.log"
                    if log.exists():
                        print(f"--- candidate {name} log tail ---\n{log.read_text(errors='replace')[-8000:]}")
                raise
    print("PASS: two isolated candidates, distinct TLS identities, denial checks; children stopped.")
    print("Not shared-room, replication, dispatch, revocation, live-harness or hosted-canary acceptance.")


def terminate(signum, _frame):
    # Unwind context managers on cancellation; never leave candidate children behind.
    raise SystemExit(128 + signum)


def main():
    signal.signal(signal.SIGTERM, terminate)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--room-ip", help="assigned local Tailscale IPv4; default: CLI discovery")
    parser.add_argument("--timeout", type=float, default=120, help="health deadline per daemon (seconds)")
    parser.add_argument("--probe-only", metavar="IP:PORT", help="read-only probe of a separately started candidate")
    parser.add_argument("--ca", type=Path)
    parser.add_argument("--cert", type=Path)
    parser.add_argument("--key", type=Path)
    parser.add_argument("--expected-pin", help="trusted server certificate SHA-256 DER fingerprint")
    args = parser.parse_args()
    if args.probe_only:
        require(all((args.ca, args.cert, args.key, args.expected_pin)),
                "probe requires --ca --cert --key --expected-pin")
        host, port = args.probe_only.rsplit(":", 1)
        ipaddress.IPv4Address(host)
        status = tls_get(host, int(port), args.ca, args.expected_pin, args.cert, args.key)
        require(status == 401, f"expected current fail-closed HTTP 401, got {status}")
        print("PASS: pinned remote mTLS connection; room access denied (401), not admission acceptance.")
    else:
        ip = args.room_ip or local_ip()
        address = ipaddress.IPv4Address(ip)
        require(address in ipaddress.ip_network("100.64.0.0/10"), "room IP must be a Tailscale IPv4")
        require(args.timeout > 0, "timeout must be positive")
        smoke(ip, args.timeout)


if __name__ == "__main__":
    main()
