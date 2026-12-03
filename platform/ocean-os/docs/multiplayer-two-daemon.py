#!/usr/bin/env python3
"""Disposable two-daemon smoke, not multiplayer acceptance. Python 3.11+, openssl."""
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

COMPONENT = Path(__file__).resolve().parents[1]
ROOM_PATH = "/v1/rooms/persistent"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def openssl(root, *args):
    subprocess.run(["openssl", *args], cwd=root, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=30)


def identities(root):
    openssl(root, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=Ocean disposable acceptance CA", "-keyout", "ca.key",
            "-out", "ca.pem")
    pins = {}
    for name in ("a", "b"):
        node = root / name
        node.mkdir(mode=0o700)
        (node / "extensions").write_text(
            f"subjectAltName=DNS:node-{name}.test\nbasicConstraints=CA:FALSE\n"
            "keyUsage=digitalSignature,keyEncipherment\n"
            "extendedKeyUsage=serverAuth,clientAuth\n")
        openssl(root, "req", "-newkey", "rsa:2048", "-nodes", "-subj",
                f"/CN=node-{name}.test", "-keyout", f"{name}/node.key",
                "-out", f"{name}/node.csr")
        openssl(root, "x509", "-req", "-in", f"{name}/node.csr", "-CA", "ca.pem",
                "-CAkey", "ca.key", "-set_serial", "1" if name == "a" else "2",
                "-days", "1", "-extfile", f"{name}/extensions", "-out", f"{name}/node.pem")
        (node / "node.key").chmod(0o600)
        (node / "ca.pem").write_bytes((root / "ca.pem").read_bytes())
        der = ssl.PEM_cert_to_DER_cert((node / "node.pem").read_text())
        pins[name] = hashlib.sha256(der).hexdigest()
    require(pins["a"] != pins["b"], "leaf certificates must have distinct identities")
    return pins


def tls_request(host, port, server_name, ca, pin, cert=None, key=None):
    context = ssl.create_default_context(cafile=str(ca))
    if cert:
        context.load_cert_chain(str(cert), str(key))
    with socket.create_connection((host, port), timeout=5) as raw:
        with context.wrap_socket(raw, server_hostname=server_name) as stream:
            actual = hashlib.sha256(stream.getpeercert(binary_form=True)).hexdigest()
            require(actual == pin.lower(), "server certificate pin mismatch (no HTTP sent)")
            # Use the literal listener address for the daemon's Host guard.
            authority = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
            stream.sendall(f"GET {ROOM_PATH} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n".encode())
            response = http.client.HTTPResponse(stream)
            response.begin()
            body = response.read(65536)
            return response.status, body


def plain_request(port, path):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, response.read(65536)
    finally:
        connection.close()


def stop_children(children):
    # Only Popen handles created here; never discover/kill existing daemons.
    for child in children:
        if child.poll() is None:
            child.terminate()
    for child in children:
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)


def local_run(binary, room_ip):
    require(binary.is_file() and os.access(binary, os.X_OK),
            f"build this branch first: cd {COMPONENT} && cargo build --locked -p ocean-daemon")
    address = ipaddress.ip_address(room_ip)
    require(not address.is_loopback and not address.is_unspecified,
            "room IP must be an assigned local Tailscale IP, not loopback")
    children = []
    with tempfile.TemporaryDirectory(prefix="ocean-two-daemon-") as directory:
        root = Path(directory)
        root.chmod(0o700)
        pins = identities(root)
        logs = []
        try:
            ports = {}
            # Allocate all four ports before starting either process.
            reservations = []
            try:
                for name in ("a", "b"):
                    ports[name] = []
                    for host in ("127.0.0.1", room_ip):
                        family = socket.AF_INET6 if ":" in host else socket.AF_INET
                        listener = socket.socket(family)
                        reservations.append(listener)
                        listener.bind((host, 0))
                        ports[name].append(listener.getsockname()[1])
            finally:
                for listener in reservations:
                    listener.close()
            for name in ("a", "b"):
                node = root / name
                home = node / "home"
                home.mkdir(mode=0o700)
                config = node / "config"
                config.mkdir(mode=0o700)
                http_port, room_port = ports[name]
                # Deliberate allowlist: no inherited provider credentials, production
                # DB paths, federation settings, plugins, proxy or launchd flags.
                env = {k: os.environ[k] for k in ("PATH", "USER", "LOGNAME", "TMPDIR") if k in os.environ}
                env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
                           OCEAN_CONFIG_DIR=str(config), OCEAN_AUTH_FILE=str(config / "auth.json"),
                           OCEAN_CODEX_AUTH_FILE=str(config / "codex.json"),
                           OCEAN_DB_PATH=str(config / "rooms.db"),
                           OCEAN_TITLES_DB_PATH=str(config / "titles.db"),
                           OCEAN_BIND=f"127.0.0.1:{http_port}",
                           OCEAN_ROOM_BIND=f"[{room_ip}]:{room_port}" if ":" in room_ip else f"{room_ip}:{room_port}",
                           OCEAN_ROOM_TLS_DIR=str(node), OCEAN_UNSUPERVISED="1", RUST_LOG="info")
                log = (node / "daemon.log").open("wb")
                logs.append(log)
                children.append(subprocess.Popen([str(binary)], cwd=home, env=env,
                                                 stdout=log, stderr=subprocess.STDOUT))
            deadline = time.monotonic() + 90
            for name, child in zip(("a", "b"), children):
                while True:
                    require(child.poll() is None, f"daemon {name} exited before readiness")
                    try:
                        status, _ = plain_request(ports[name][0], "/health")
                        if status == 200:
                            break
                    except (OSError, http.client.HTTPException):
                        pass
                    require(time.monotonic() < deadline, f"daemon {name} health timed out")
                    time.sleep(0.2)
            for name, peer in (("a", "b"), ("b", "a")):
                http_port, room_port = ports[name]
                require(plain_request(http_port, ROOM_PATH)[0] == 401,
                        f"daemon {name}: unauthenticated HTTP room request was not denied")
                args = (room_ip, room_port, f"node-{name}.test", root / "ca.pem", pins[name])
                try:
                    tls_request(*args)
                except (ssl.SSLError, ConnectionError, http.client.HTTPException):
                    pass
                else:
                    raise RuntimeError(f"daemon {name}: missing client certificate reached HTTP")
                status, body = tls_request(*args, root / peer / "node.pem", root / peer / "node.key")
                require(status == 401 and json.loads(body).get("error") == "room_access_denied",
                        f"daemon {name}: unenrolled certificate was not denied: {status} {body!r}")
                print(f"PASS {name}: health=200, HTTP rooms=401, no-cert TLS rejected, "
                      f"peer-cert rooms=401, server SHA256={pins[name]}", flush=True)
                require(child_alive(children), "a child daemon exited during probes")
            for name in ("a", "b"):
                for db in ("rooms.db", "titles.db"):
                    require((root / name / "config" / db).is_file(), f"missing isolated {name}/{db}")
            print("PASS: two distinct TLS identities; startup and denial only. Not multiplayer acceptance.")
        except BaseException:
            for name in ("a", "b"):
                path = root / name / "daemon.log"
                if path.exists():
                    print(f"--- daemon {name} log tail ---\n{path.read_text(errors='replace')[-8000:]}")
            raise
        finally:
            stop_children(children)
            for log in logs:
                log.close()


def child_alive(children):
    return all(child.poll() is None for child in children)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    local = sub.add_parser("local", help="start two disposable candidate daemons")
    local.add_argument("--daemon", type=Path, default=COMPONENT / "target/debug/ocean-daemon")
    local.add_argument("--room-ip", required=True, help="this machine's assigned Tailscale IP")
    probe = sub.add_parser("probe", help="denial-only probe of an explicitly supplied second test node")
    for option in ("host", "server-name", "ca", "cert", "key", "pin"):
        probe.add_argument("--" + option, required=True)
    probe.add_argument("--port", type=int, required=True)
    args = parser.parse_args()
    # Normal interruption must still reap children and remove disposable keys.
    def interrupt(*_):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, interrupt)
    if args.mode == "local":
        local_run(args.daemon.resolve(), args.room_ip)
    else:
        status, body = tls_request(args.host, args.port, args.server_name, args.ca,
                                   args.pin, args.cert, args.key)
        require(status == 401 and json.loads(body).get("error") == "room_access_denied",
                f"expected denial from test node, got {status}")
        print("PASS: pinned test listener, client certificate, room denial; not shared-room acceptance")


if __name__ == "__main__":
    main()
