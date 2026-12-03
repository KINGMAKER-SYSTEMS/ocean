#!/usr/bin/env python3
"""Disposable two-daemon smoke; not enrolled two-machine acceptance."""
import argparse
import hashlib
import http.client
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

WORKSPACE = Path(__file__).resolve().parents[1]


def openssl(root, *args):
    subprocess.run(["openssl", *args], cwd=root, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def identities(root):
    openssl(root, "req", "-x509", "-newkey", "ec", "-pkeyopt",
            "ec_paramgen_curve:P-256", "-nodes", "-keyout", "ca.key", "-out",
            "ca.pem", "-days", "1", "-subj", "/CN=Disposable Ocean CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    (root / "ext.cnf").write_text(
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=DNS:ocean-room.test\n")
    pins = []
    for name in ("a", "b"):
        node = root / name
        node.mkdir(mode=0o700)
        shutil.copyfile(root / "ca.pem", node / "ca.pem")
        openssl(root, "req", "-new", "-newkey", "ec", "-pkeyopt",
                "ec_paramgen_curve:P-256", "-nodes", "-keyout", f"{name}/node.key",
                "-out", f"{name}/node.csr", "-subj", f"/CN=Ocean {name}")
        (node / "node.key").chmod(0o600)
        openssl(root, "x509", "-req", "-in", f"{name}/node.csr", "-CA", "ca.pem",
                "-CAkey", "ca.key", "-CAcreateserial", "-out", f"{name}/node.pem",
                "-days", "1", "-extfile", "ext.cnf")
        der = ssl.PEM_cert_to_DER_cert((node / "node.pem").read_text())
        pins.append(hashlib.sha256(der).hexdigest())
    if pins[0] == pins[1]:
        raise RuntimeError("identities must be distinct")
    return pins


def free_port(address, used):
    # The daemon must bind itself; a competing bind fails the run, never kills it.
    while True:
        with socket.socket() as sock:
            sock.bind((address, 0))
            port = sock.getsockname()[1]
        if port not in used:
            used.add(port)
            return port


def http_status(port, path):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        return response.status
    finally:
        conn.close()


def tls_probe(root, client, address, port, expected):
    context = ssl.create_default_context(cafile=str(root / "ca.pem"))
    if client:
        context.load_cert_chain(root / client / "node.pem", root / client / "node.key")
    with socket.create_connection((address, port), timeout=3) as raw:
        with context.wrap_socket(raw, server_hostname="ocean-room.test") as stream:
            actual = hashlib.sha256(stream.getpeercert(binary_form=True)).hexdigest()
            if actual != expected:
                raise RuntimeError("live server certificate pin mismatch")
            request = (f"GET /v1/me HTTP/1.1\r\nHost: {address}:{port}\r\n"
                       "Connection: close\r\n\r\n").encode()
            stream.sendall(request)
            return stream.recv(4096)


def stop(children):
    # Only retained Popen handles, never PID lookup/pkill or service management.
    for child in children:
        if child.poll() is None:
            child.terminate()
    for child in children:
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def run(binary, address):
    children = []
    logs = []
    with tempfile.TemporaryDirectory(prefix="ocean-two-daemon-") as tmp:
        root = Path(tmp)
        root.chmod(0o700)
        try:
            pins = identities(root)
            used = set()
            ports = []
            for name in ("a", "b"):
                node = root / name
                config = node / "config"
                config.mkdir()
                (node / "auth.json").write_text("{}")
                (node / "codex.json").write_text("{}")
                api = free_port("127.0.0.1", used)
                room = free_port(address, used)
                ports.append((api, room))
                # Allowlist, not inherited Ocean/provider/plugin credentials.
                env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "SYSTEMROOT")
                       if key in os.environ}
                env.update(HOME=str(node), XDG_CONFIG_HOME=str(node / "xdg"),
                           OCEAN_CONFIG_DIR=str(config), OCEAN_UNSUPERVISED="1",
                           OCEAN_BIND=f"127.0.0.1:{api}", OCEAN_ROOM_BIND=f"{address}:{room}",
                           OCEAN_ROOM_TLS_DIR=str(node), OCEAN_DB_PATH=str(config / "rooms.db"),
                           OCEAN_TITLES_DB_PATH=str(config / "titles.db"),
                           OCEAN_AUTH_FILE=str(node / "auth.json"),
                           OCEAN_CODEX_AUTH_FILE=str(node / "codex.json"),
                           OCEAN_AGENTS_DIR=str(node / "agents"),
                           OCEAN_PLUGINS_DIR=str(node / "plugins"), OCEAN_YOLO="0")
                log = open(node / "daemon.log", "wb")
                logs.append(log)
                children.append(subprocess.Popen([str(binary)], cwd=node, env=env,
                                                 stdout=log, stderr=subprocess.STDOUT))
            deadline = time.monotonic() + 90
            for child, (api, room), pin in zip(children, ports, pins):
                while True:
                    if child.poll() is not None:
                        raise RuntimeError(f"candidate exited: {child.returncode}")
                    try:
                        if http_status(api, "/health") == 200:
                            break
                    except OSError:
                        pass
                    if time.monotonic() > deadline:
                        raise RuntimeError("candidate startup timed out")
                    time.sleep(0.2)
                if http_status(api, "/v1/me") != 401:
                    raise RuntimeError("unauthenticated room identity was not rejected")
                peer = "b" if pin == pins[0] else "a"
                response = tls_probe(root, peer, address, room, pin)
                # Production intentionally rejects same-host sources, even with mTLS.
                if not response.startswith((b"HTTP/1.1 401", b"HTTP/1.1 403")):
                    raise RuntimeError(f"same-host room request not denied: {response!r}")
                try:
                    response = tls_probe(root, None, address, room, pin)
                except (ssl.SSLError, ConnectionError):
                    response = b""
                if response:
                    raise RuntimeError("client without certificate received HTTP bytes")
                print(json.dumps({"health": 200, "unauthenticated": 401,
                                  "api_port": api, "room_port": room, "certificate_sha256": pin}))
            if any(child.poll() is not None for child in children):
                raise RuntimeError("candidate exited during probes")
            for name in ("a", "b"):
                for db in ("rooms.db", "titles.db"):
                    if not (root / name / "config" / db).is_file():
                        raise RuntimeError(f"missing isolated database: {name}/{db}")
            print("PASS: two distinct live TLS identities; startup and denial only, not multiplayer acceptance")
        except BaseException:
            stop(children)
            for log in logs:
                log.flush()
                print(Path(log.name).read_text(errors="replace")[-12000:])
            raise
        finally:
            stop(children)
            for log in logs:
                log.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, required=True,
                        help="candidate built from this checkout (never an installed binary)")
    parser.add_argument("--room-ip", help="this machine's assigned Tailscale IPv4 (default: tailscale ip -4)")
    args = parser.parse_args()
    address = args.room_ip or subprocess.check_output(["tailscale", "ip", "-4"], text=True).strip()
    socket.inet_pton(socket.AF_INET, address)
    binary = args.daemon.resolve(strict=True)
    # Refuse installation paths and unrelated executables; caller builds first.
    if not binary.is_relative_to(WORKSPACE / "target") or binary.name != "ocean-daemon":
        parser.error("--daemon must be ocean-daemon under this checkout's target directory")
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    run(binary, address)


if __name__ == "__main__":
    main()
