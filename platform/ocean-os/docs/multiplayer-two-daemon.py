#!/usr/bin/env python3
"""Disposable two-daemon certificate rehearsal; never installs or supervises Ocean."""
import argparse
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

ROOM_PATH = "/v1/rooms/persistent/acceptance/replication/transcript"
SERVER_NAME = "ocean-room.test"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def pin(path):
    der = ssl.PEM_cert_to_DER_cert(path.read_text())
    return hashlib.sha256(der).hexdigest()


def certificates(root):
    """One disposable CA, independently generated dual-use node keys."""
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=root, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    openssl("req", "-sha256", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve",
            "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "1",
            "-subj", "/CN=Disposable Ocean acceptance CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    (root / "extensions.cnf").write_text(
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=DNS:ocean-room.test\n")
    result = {}
    for name in ("a", "b"):
        node = root / name
        node.mkdir(mode=0o700)
        shutil.copyfile(root / "ca.pem", node / "ca.pem")
        openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve",
                "-nodes", "-keyout", str(node / "node.key"), "-out", f"{name}.csr",
                "-subj", f"/CN=acceptance-{name}")
        openssl("x509", "-sha256", "-req", "-in", f"{name}.csr", "-CA", "ca.pem", "-CAkey",
                "ca.key", "-CAcreateserial", "-out", str(node / "node.pem"), "-days",
                "1", "-extfile", "extensions.cnf")
        # macOS LibreSSL emits SEC1 EC keys; ring expects PKCS#8 here.
        openssl("pkcs8", "-topk8", "-nocrypt", "-in", str(node / "node.key"),
                "-out", str(node / "node.pkcs8"))
        (node / "node.pkcs8").replace(node / "node.key")
        (node / "node.key").chmod(0o600)
        result[name] = pin(node / "node.pem")
    require(result["a"] != result["b"], "node certificates must be distinct")
    return result


def request(address, path, method="GET", body=None, operator=None):
    connection = http.client.HTTPConnection(*address, timeout=3)
    headers = {}
    if body is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(body)
    if operator is not None:
        headers["X-Ocean-Operator"] = operator
    try:
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        return response.status, response.read(65536)
    finally:
        connection.close()


def probe(address, tls_dir, server_name, server_pin, client=True):
    """Authenticate CA/name AND exact leaf pin before sending any HTTP bytes."""
    context = ssl.create_default_context(cafile=str(tls_dir / "ca.pem"))
    if client:
        context.load_cert_chain(tls_dir / "node.pem", tls_dir / "node.key")
    with socket.create_connection(address, timeout=5) as raw:
        with context.wrap_socket(raw, server_hostname=server_name) as stream:
            actual = hashlib.sha256(stream.getpeercert(binary_form=True)).hexdigest()
            require(actual == server_pin, "server certificate pin mismatch (no HTTP sent)")
            stream.sendall((f"GET {ROOM_PATH} HTTP/1.1\r\nHost: {address[0]}\r\n"
                            "Connection: close\r\n\r\n").encode())
            response = http.client.HTTPResponse(stream)
            response.begin()
            return response.status, response.read(65536)


def free_port(ip):
    # Selection is inherently racy; daemon startup and health/PID checks below
    # fail closed on a collision. Never stop the process owning an occupied port.
    with socket.socket() as listener:
        listener.bind((ip, 0))
        return listener.getsockname()[1]


def stop(children):
    for child in children:
        if child.poll() is None:
            child.terminate()
    for child in children:
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=10)


def local(args):
    daemon = args.daemon.resolve(strict=True)
    require(daemon.is_file() and os.access(daemon, os.X_OK), "candidate is not executable")
    room_ip = args.room_ip
    if not room_ip:
        status = json.loads(subprocess.check_output(["tailscale", "status", "--json"]))
        require(status.get("BackendState") == "Running", "Tailscale must be running")
        room_ip = next(ip for ip in status["Self"]["TailscaleIPs"]
                       if ipaddress.ip_address(ip).version == 4)
    address = ipaddress.ip_address(room_ip)
    require(address.version == 4 and not address.is_loopback and not address.is_unspecified,
            "--room-ip must be this machine's assigned IPv4 Tailscale IP")
    # The daemon independently validates the address against LocalAPI.
    children = []
    logs = []
    old_umask = os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(prefix="ocean-two-daemon-") as temporary:
            root = Path(temporary)
            try:
                pins = certificates(root)
                nodes = {}
                for name in ("a", "b"):
                    home = root / name
                    config = home / "config"
                    config.mkdir()
                    # A fresh HOME and allowlisted environment prevent discovery of
                    # real credentials, plugins, replica configs or provider keys.
                    env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "SystemRoot")
                           if key in os.environ}
                    local_address = ("127.0.0.1", free_port("127.0.0.1"))
                    room = (room_ip, free_port(room_ip))
                    env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
                               OCEAN_CONFIG_DIR=str(config), OCEAN_DB_PATH=str(config / "rooms.db"),
                               OCEAN_TITLES_DB_PATH=str(config / "titles.db"),
                               OCEAN_AUTH_FILE=str(config / "auth.json"),
                               OCEAN_CODEX_AUTH_FILE=str(config / "codex-auth.json"),
                               OCEAN_BIND=f"{local_address[0]}:{local_address[1]}",
                               OCEAN_ROOM_BIND=f"{room[0]}:{room[1]}",
                               OCEAN_ROOM_TLS_DIR=str(home), OCEAN_YOLO="0",
                               OCEAN_UNSUPERVISED="1", OCEAN_MODEL="gpt-4o")
                    log = open(home / "daemon.log", "wb")
                    logs.append(log)
                    child = subprocess.Popen([str(daemon)], cwd=home, env=env,
                                             stdout=log, stderr=subprocess.STDOUT)
                    children.append(child)
                    nodes[name] = (local_address, room, config, child)
                deadline = time.monotonic() + args.startup_timeout
                for name, (local_address, room, config, child) in nodes.items():
                    while True:
                        require(child.poll() is None, f"daemon {name} exited during startup")
                        try:
                            status, _ = request(local_address, "/health")
                            if status == 200:
                                break
                        except (OSError, http.client.HTTPException):
                            pass
                        require(time.monotonic() < deadline, f"daemon {name} health timeout")
                        time.sleep(0.1)
                    require(request(local_address, ROOM_PATH)[0] == 401,
                            f"daemon {name} allowed unauthenticated loopback room access")
                    for database in ("rooms.db", "titles.db"):
                        require((config / database).is_file(), f"missing isolated {database}")
                    operator = (config / "operator.key").read_text().strip()
                    endpoint = "/v1/multiplayer/enrollments"
                    for i, peer in enumerate(("a", "b"), 1):
                        body = dict(certificate_sha256=pins[peer], node_key=f"nodekey:test-{peer}",
                                    user_id=i, member_id=f"test-{peer}")
                        require(request(local_address, endpoint, "PUT", body, operator)[0] == 200,
                                f"daemon {name} did not enroll distinct pin {peer}")
                    conflict = dict(certificate_sha256=pins["a"], node_key="nodekey:imposter",
                                    user_id=99, member_id="imposter")
                    require(request(local_address, endpoint, "PUT", conflict, operator)[0] == 409,
                            "one certificate was rebound to another identity")
                    other = "b" if name == "a" else "a"
                    require(probe(room, root / other, SERVER_NAME, pins[name])[0] == 401,
                            "same-machine certificate unexpectedly admitted as remote peer")
                    try:
                        probe(room, root / other, SERVER_NAME, pins[name], client=False)
                    except ssl.SSLError:
                        pass
                    else:
                        raise RuntimeError("room listener accepted a client without a certificate")
                    try:
                        probe(room, root / other, SERVER_NAME, pins[other])
                    except RuntimeError as error:
                        require("pin mismatch" in str(error), str(error))
                    else:
                        raise RuntimeError("wrong server pin accepted")
                    revoked = dict(certificate_sha256=pins[other])
                    status, body = request(local_address, endpoint, "DELETE", revoked, operator)
                    require(status == 200 and json.loads(body)["revoked"] is True,
                            "certificate revocation failed")
                    # Revoking the other pin must leave this pin independently present.
                    status, body = request(local_address, endpoint, "DELETE",
                                           dict(certificate_sha256=pins[name]), operator)
                    require(status == 200 and json.loads(body)["revoked"] is True,
                            "revoking peer also removed this node's certificate")
                    require(child.poll() is None, f"daemon {name} died during checks")
                    print(f"PASS {name}: health, denial, mTLS, pin separation, enrollment and revocation")
                print("PASS two candidate daemons; not two-machine multiplayer acceptance")
            except BaseException:
                stop(children)
                for name in ("a", "b"):
                    log = root / name / "daemon.log"
                    if log.exists():
                        print(f"--- {name} log tail ---\n{log.read_text(errors='replace')[-8000:]}")
                raise
            finally:
                stop(children)
                for log in logs:
                    log.close()
    finally:
        os.umask(old_umask)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", type=Path, help="candidate binary built from this branch (local mode)")
    parser.add_argument("--room-ip", help="local assigned Tailscale IPv4 (default: tailscale status)")
    parser.add_argument("--startup-timeout", type=float, default=90)
    parser.add_argument("--probe", metavar="IP:PORT", help="denial-only probe of an owner-controlled remote candidate")
    parser.add_argument("--tls-dir", type=Path, help="probe client ca.pem, node.pem, node.key")
    parser.add_argument("--server-name", default=SERVER_NAME)
    parser.add_argument("--server-pin", help="trusted remote leaf certificate SHA-256 hex")
    args = parser.parse_args()
    if args.probe:
        if args.daemon or not args.tls_dir or not args.server_pin:
            parser.error("--probe requires --tls-dir and --server-pin, not --daemon")
        host, port = args.probe.rsplit(":", 1)
        ipaddress.IPv4Address(host)  # direct literal only, no proxy/DNS rewriting
        require(probe((host, int(port)), args.tls_dir, args.server_name,
                      args.server_pin.lower())[0] == 401, "expected unenrolled remote denial")
        print("PASS pinned remote TLS and unenrolled denial only")
    else:
        if not args.daemon:
            parser.error("local mode requires --daemon pointing to a candidate build")
        local(args)


if __name__ == "__main__":
    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")
    signal.signal(signal.SIGTERM, interrupted)
    main()
