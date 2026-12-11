#!/usr/bin/env python3
"""Offline candidate-daemon smoke. No installed executable or service is used."""
import argparse
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import tempfile
import time

WORKSPACE = Path(__file__).resolve().parent.parent
CHILD = "two_daemon_acceptance::child"
ROOM = "/v1/rooms/persistent/acceptance/replication/receipts/not-enrolled"


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def candidate():
    """Cargo supplies the exact freshly built test executable, not a PATH binary."""
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", "ocean-daemon", "--bin", "ocean-daemon",
         "--no-run", "--message-format=json"], cwd=WORKSPACE,
        stdout=subprocess.PIPE, text=True, check=True)
    artifacts = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
    matches = [a["executable"] for a in artifacts
               if a.get("reason") == "compiler-artifact" and a.get("executable")
               and a["target"]["name"] == "ocean-daemon" and a["profile"]["test"]]
    check(len(matches) == 1, "Cargo did not produce exactly one daemon test executable")
    return matches[0]


def openssl(*args):
    subprocess.run(["openssl", *map(str, args)], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def identities(root):
    ca = root / "ca.pem"
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=Ocean disposable acceptance CA", "-keyout", root / "ca.key",
            "-out", ca, "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    pins = []
    for serial, name in enumerate(("a", "b"), 1):
        node = root / name
        node.mkdir(mode=0o700)
        (node / "ca.pem").write_bytes(ca.read_bytes())
        extensions = node / "extensions"
        extensions.write_text("basicConstraints=critical,CA:FALSE\n"
                              "keyUsage=critical,digitalSignature,keyEncipherment\n"
                              "extendedKeyUsage=serverAuth,clientAuth\n"
                              f"subjectAltName=DNS:node-{name}\n")
        openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN=node-{name}",
                "-keyout", node / "node.key", "-out", node / "node.csr")
        (node / "node.key").chmod(0o600)
        openssl("x509", "-req", "-in", node / "node.csr", "-CA", ca,
                "-CAkey", root / "ca.key", "-set_serial", serial, "-days", "1",
                "-extfile", extensions, "-out", node / "node.pem")
        der = ssl.PEM_cert_to_DER_cert((node / "node.pem").read_text())
        pins.append(hashlib.sha256(der).hexdigest())
    check(pins[0] != pins[1], "candidate certificate identities must differ")
    return pins


def ports(count):
    # Reserve together to avoid duplicates. Release immediately before spawning;
    # a concurrent bind race fails the run, never kills the occupying process.
    sockets = []
    try:
        for _ in range(count):
            sock = socket.socket()
            sockets.append(sock)
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


def request(port, path):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def probe(host, port, server_name, ca, certificate, key, expected_pin):
    """Read-only direct TLS probe, also usable against an owner-controlled peer."""
    context = ssl.create_default_context(cafile=str(ca))
    # TLS 1.2 completes client authentication inside wrap_socket; unlike TLS 1.3
    # it cannot defer the missing-certificate alert until the first HTTP write.
    context.maximum_version = ssl.TLSVersion.TLSv1_2
    if certificate:
        context.load_cert_chain(str(certificate), str(key))
    with socket.create_connection((host, port), timeout=3) as raw:
        with context.wrap_socket(raw, server_hostname=server_name) as tls:
            observed = hashlib.sha256(tls.getpeercert(binary_form=True)).hexdigest()
            check(observed == expected_pin.lower(), "unexpected server certificate identity")
            tls.sendall(f"GET {ROOM} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n".encode())
            response = http.client.HTTPResponse(tls)
            response.begin()
            status = response.status
            response.close()  # Status only; never buffer a peer-controlled body.
            return status


def reject_anonymous_tls(host, port, server_name, ca):
    context = ssl.create_default_context(cafile=str(ca))
    context.maximum_version = ssl.TLSVersion.TLSv1_2
    with socket.create_connection((host, port), timeout=3) as raw:
        try:
            with context.wrap_socket(raw, server_hostname=server_name):
                pass
        except ssl.SSLError as error:
            check(error.reason in ("SSLV3_ALERT_HANDSHAKE_FAILURE",
                                   "TLSV13_ALERT_CERTIFICATE_REQUIRED"),
                  f"unexpected anonymous TLS failure: {error}")
            return
    raise RuntimeError("certificate-less TLS handshake was accepted")


@contextmanager
def defer_termination():
    """Defer Python signal exceptions until a child is registered or reaped.

    Unlike pthread_sigmask, this does not pass blocked signals to the child.
    """
    pending = []
    previous = {sig: signal.getsignal(sig) for sig in (signal.SIGINT, signal.SIGTERM)}
    try:
        for sig in previous:
            signal.signal(sig, lambda signum, _frame: pending.append(signum))
        yield
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
        if pending:
            raise KeyboardInterrupt("termination requested")


def stop(children):
    # Popen retains/reaps only our own direct children; no PID search or service commands.
    for child in children:
        if child.poll() is None:
            child.send_signal(signal.SIGTERM)
    for child in children:
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)


def run(executable, root):
    pins = identities(root)
    allocated = ports(4)
    children, logs = [], []
    try:
        for index, name in enumerate(("a", "b")):
            node = root / name
            config = node / "config"
            config.mkdir(mode=0o700)
            home = node / "home"
            home.mkdir(mode=0o700)
            # Deliberately do not inherit provider credentials, Ocean settings,
            # proxy variables or Tailscale configuration. HOME stays unchanged;
            # explicit synthetic auth/config/XDG paths isolate candidate state.
            env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "SystemRoot", "HOME")
                   if key in os.environ}
            env.update(XDG_CONFIG_HOME=str(home / ".config"),
                XDG_CACHE_HOME=str(home / ".cache"), XDG_DATA_HOME=str(home / ".local/share"),
                       OCEAN_TEST_TWO_DAEMON="1", OCEAN_UNSUPERVISED="1",
                       OCEAN_MODEL="fake-ok",
                       OCEAN_BIND=f"127.0.0.1:{allocated[index * 2]}",
                       OCEAN_ROOM_BIND=f"127.0.0.1:{allocated[index * 2 + 1]}",
                       OCEAN_ROOM_TLS_DIR=str(node), OCEAN_CONFIG_DIR=str(config),
                       OCEAN_DB_PATH=str(config / "rooms.db"),
                       OCEAN_TITLES_DB_PATH=str(config / "titles.db"),
                       OCEAN_AUTH_FILE=str(config / "absent-auth.json"),
                       OCEAN_CODEX_AUTH_FILE=str(config / "absent-codex.json"),
                       OCEAN_SHUTDOWN_GRACE_SECS="1", OCEAN_SHUTDOWN_HARD_CEILING_SECS="3")
            log = (node / "daemon.log").open("wb")
            logs.append(log)
            with defer_termination():
                children.append(subprocess.Popen(
                    [executable, "--exact", CHILD, "--ignored", "--nocapture"],
                    cwd=home, env=env, stdout=log, stderr=subprocess.STDOUT))
        deadline = time.monotonic() + 90
        for index, child in enumerate(children):
            while True:
                check(child.poll() is None, f"candidate {index} exited before readiness")
                try:
                    if request(allocated[index * 2], "/health")[0] == 200:
                        break
                except (OSError, http.client.HTTPException):
                    pass
                check(time.monotonic() < deadline, "candidate startup timed out")
                time.sleep(0.2)
        for index, name in enumerate(("a", "b")):
            node, peer = root / name, root / ("b" if name == "a" else "a")
            check(request(allocated[index * 2], ROOM)[0] == 401,
                  "unauthenticated general-listener request was not rejected")
            for database in ("rooms.db", "titles.db"):
                check((node / "config" / database).is_file(), f"missing isolated {database}")
            args = ("127.0.0.1", allocated[index * 2 + 1], f"node-{name}", node / "ca.pem")
            # Peer key proves possession; server leaf must match its own unique pin.
            check(probe(*args, peer / "node.pem", peer / "node.key", pins[index]) == 401,
                  "same-host room request unexpectedly admitted")
            try:
                probe(*args, peer / "node.pem", peer / "node.key", pins[1 - index])
            except RuntimeError as error:
                check(str(error) == "unexpected server certificate identity", str(error))
            else:
                raise RuntimeError("wrong server certificate pin was accepted")
            reject_anonymous_tls(*args)
            check(child_alive(children), "candidate exited during probes")
            print(f"PASS node {name}: health=200; room=401; mTLS client required; pin={pins[index]}")
        print("PASS two isolated candidate daemons. NOT two-machine multiplayer acceptance.")
    finally:
        with defer_termination():
            stop(children)
            for log in logs:
                log.close()


def child_alive(children):
    return all(child.poll() is None for child in children)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe-peer", metavar="HOST:PORT", help="read-only TLS probe; starts no daemon")
    parser.add_argument("--server-name")
    parser.add_argument("--ca", type=Path)
    parser.add_argument("--certificate", type=Path)
    parser.add_argument("--key", type=Path)
    parser.add_argument("--expected-pin")
    args = parser.parse_args()
    if args.probe_peer:
        if not all((args.server_name, args.ca, args.certificate, args.key, args.expected_pin)):
            parser.error("peer probe requires --server-name, --ca, --certificate, --key, --expected-pin")
        host, port = args.probe_peer.rsplit(":", 1)
        status = probe(host, int(port), args.server_name, args.ca, args.certificate, args.key, args.expected_pin)
        print(f"Verified peer certificate; receipt probe HTTP {status}. Not multiplayer acceptance.")
        return
    executable = candidate()
    old_umask = os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(prefix="ocean-two-daemon-") as directory:
            root = Path(directory)
            try:
                run(executable, root)
            except BaseException:
                for log in root.glob("*/daemon.log"):
                    print(f"--- {log.parent.name} daemon log ---\n{log.read_text(errors='replace')}")
                raise
    finally:
        os.umask(old_umask)


if __name__ == "__main__":
    # Convert termination into unwinding so the finally block reaps owned children.
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    main()
