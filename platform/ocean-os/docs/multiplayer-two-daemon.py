#!/usr/bin/env python3
"""Disposable two-daemon mTLS smoke; never installs or contacts model providers."""
import argparse
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import tempfile
import time


ROOM_PATH = "/v1/rooms/persistent/acceptance/replication/transcript"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def openssl(root, *args):
    subprocess.run(["openssl", *args], cwd=root, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=30)


def certificates(root):
    openssl(root, "req", "-x509", "-sha256", "-newkey", "ec", "-pkeyopt",
            "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve", "-nodes", "-keyout", "ca.key", "-out",
            "ca.pem", "-days", "1", "-subj", "/CN=Disposable Ocean Acceptance CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    (root / "extensions.cnf").write_text(
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=serverAuth,clientAuth\n"
        "subjectAltName=DNS:ocean-room.test\n")
    for name in ("a", "b"):
        node = root / name
        node.mkdir(mode=0o700)
        openssl(root, "req", "-new", "-newkey", "ec", "-pkeyopt",
                "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve", "-nodes", "-keyout", f"{name}/node.key",
                "-out", f"{name}/node.csr", "-subj", f"/CN=acceptance-{name}")
        openssl(root, "x509", "-req", "-sha256", "-in", f"{name}/node.csr", "-CA", "ca.pem",
                "-CAkey", "ca.key", "-CAcreateserial", "-out", f"{name}/node.pem",
                "-days", "1", "-extfile", "extensions.cnf")
        (node / "node.key").chmod(0o600)
        (node / "ca.pem").write_bytes((root / "ca.pem").read_bytes())
    (root / "ca.key").chmod(0o600)


def pin(cert):
    return hashlib.sha256(ssl.PEM_cert_to_DER_cert(Path(cert).read_text())).hexdigest()


def tls_probe(address, ca, cert, key, expected_pin):
    """Read-only probe usable against a separately provisioned second node."""
    host, port = address.rsplit(":", 1)
    context = ssl.create_default_context(cafile=str(ca))
    if cert:
        context.load_cert_chain(str(cert), str(key))
    with socket.create_connection((host, int(port)), timeout=5) as raw:
        with context.wrap_socket(raw, server_hostname="ocean-room.test") as conn:
            actual = hashlib.sha256(conn.getpeercert(binary_form=True)).hexdigest()
            require(actual == expected_pin, "server certificate pin mismatch")
            conn.sendall((f"GET {ROOM_PATH} HTTP/1.1\r\nHost: {host}:{port}\r\n"
                          "Connection: close\r\n\r\n").encode())
            response = http.client.HTTPResponse(conn)
            response.begin()
            body = response.read(65536)
            return response.status, body


def unused_port(host):
    # The daemon cannot inherit a bound socket. A raced bind fails startup;
    # readiness also checks child liveness and the room certificate pin.
    with socket.socket() as sock:
        sock.bind((host, 0))
        return sock.getsockname()[1]


def child_environment(node, host, http_port, room_port):
    # Do not inherit provider credentials, service configuration or repo-CWD bypasses.
    env = {k: os.environ[k] for k in ("PATH", "TMPDIR", "LANG", "SYSTEMROOT")
           if k in os.environ}
    env.update(HOME=str(node), XDG_CONFIG_HOME=str(node / "xdg"),
               OCEAN_CONFIG_DIR=str(node / "config"),
               OCEAN_DB_PATH=str(node / "rooms.db"),
               OCEAN_TITLES_DB_PATH=str(node / "titles.db"),
               OCEAN_AUTH_FILE=str(node / "auth.json"),
               OCEAN_CODEX_AUTH_FILE=str(node / "codex-auth.json"),
               OCEAN_UNSUPERVISED="1", OCEAN_BIND=f"127.0.0.1:{http_port}",
               OCEAN_ROOM_BIND=f"{host}:{room_port}", OCEAN_ROOM_TLS_DIR=str(node))
    return env


def stop_children(children):
    # Popen retains ownership of an unreaped child PID. Never use pkill, launchctl,
    # process-name matching, or a PID read from a file.
    for child in children:
        if child.poll() is None:
            child.terminate()
    for child in children:
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)


def wait_health(child, port, timeout=90):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        require(child.poll() is None, f"candidate exited with {child.returncode}")
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
        try:
            conn.request("GET", "/health")
            response = conn.getresponse()
            if response.status == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
        time.sleep(0.1)
    raise RuntimeError("candidate health timed out")


def run_pair(root, daemon, host):
    certificates(root)
    pins = {name: pin(root / name / "node.pem") for name in ("a", "b")}
    require(pins["a"] != pins["b"], "identities must differ")
    children, nodes = [], []
    try:
        for name in ("a", "b"):
            node = root / name
            http_port, room_port = unused_port("127.0.0.1"), unused_port(host)
            env = child_environment(node, host, http_port, room_port)
            with (node / "daemon.log").open("wb") as log:
                child = subprocess.Popen([str(daemon)], cwd=node, env=env,
                                         stdin=subprocess.DEVNULL, stdout=log, stderr=log)
            children.append(child)
            nodes.append((name, node, http_port, room_port))
        for child, (name, node, http_port, room_port) in zip(children, nodes):
            wait_health(child, http_port)
            address = f"{host}:{room_port}"
            # A trusted client certificate reaches HTTP, but local-source and
            # unenrolled access must still be denied. No authority is fabricated.
            other = root / ("b" if name == "a" else "a")
            status, body = tls_probe(address, node / "ca.pem", other / "node.pem",
                                     other / "node.key", pins[name])
            require(status == 401 and b"room_access_denied" in body,
                    f"{name}: expected room denial, got {status} {body!r}")
            try:
                tls_probe(address, node / "ca.pem", None, None, pins[name])
            except (ssl.SSLError, ConnectionError, http.client.HTTPException):
                pass
            else:
                raise RuntimeError(f"{name}: TLS accepted a missing client certificate")
            require(child.poll() is None, f"{name}: candidate exited during probes")
            require((node / "rooms.db").is_file() and (node / "titles.db").is_file(),
                    f"{name}: isolated databases missing")
            print(f"{name}: health=200, peer_pin={pins[name]}, no-cert=TLS rejection, "
                  "other-cert=401", flush=True)
        require(all(child.poll() is None for child in children), "pair not simultaneously alive")
        print("PASS: two isolated candidates; distinct TLS identities; denial only. "
              "Not two-machine room/factory acceptance.")
    except BaseException:
        for _, node, _, _ in nodes:
            print(f"--- {node.name} log tail ---\n" +
                  (node / "daemon.log").read_text(errors="replace")[-6000:])
        raise
    finally:
        stop_children(children)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    local = sub.add_parser("local", help="start two disposable candidates (local Tailscale required)")
    local.add_argument("--daemon", type=Path, required=True, help="explicit candidate binary built from this checkout")
    local.add_argument("--room-ip", required=True, type=ipaddress.IPv4Address,
                       help="this machine's assigned Tailscale IPv4; validated by daemon LocalAPI")
    local.add_argument("--keep", action="store_true", help="retain owner-only scratch/logs/certificates")
    remote = sub.add_parser("probe", help="read-only denial probe of an independently provisioned node")
    remote.add_argument("--address", required=True, help="literal IPv4:port; no proxy or Serve")
    for flag in ("ca", "cert", "key"):
        remote.add_argument(f"--{flag}", type=Path, required=True)
    remote.add_argument("--expected-pin", required=True, help="SHA-256 of exact server certificate DER")
    args = parser.parse_args()
    if args.mode == "probe":
        ipaddress.IPv4Address(args.address.rsplit(":", 1)[0])
        status, body = tls_probe(args.address, args.ca, args.cert, args.key, args.expected_pin)
        require(status == 401 and b"room_access_denied" in body, f"expected denial; got {status} {body!r}")
        print("PASS: pinned peer denied the supplied identity (not admission or acceptance)")
        return
    daemon = args.daemon.resolve(strict=True)
    require(daemon.is_file() and os.access(daemon, os.X_OK), "candidate must be executable")
    require(not args.room_ip.is_loopback and not args.room_ip.is_unspecified,
            "room listener requires an assigned Tailscale IP")
    root = Path(tempfile.mkdtemp(prefix="ocean-two-daemon-"))
    # OpenSSL creates the CA key too; keep all generated material owner-only.
    previous_umask = os.umask(0o077)
    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")
    signal.signal(signal.SIGTERM, interrupted)
    try:
        run_pair(root, daemon, str(args.room_ip))
    finally:
        os.umask(previous_umask)
        if args.keep:
            print(f"Retained scratch (contains disposable private keys): {root}")
        else:
            import shutil
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
