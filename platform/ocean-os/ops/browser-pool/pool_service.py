#!/usr/bin/env python3
"""Browser pool: the Docker runtime wrapper and the in-memory lease model.

The daemon's remote-browser backend leases a containerised browser from this
pool. ``DockerRuntime`` is the only code that talks to Docker, and it does so
through the ``docker`` command line so ``--context colima`` and friends work
unchanged. ``PoolService`` owns the leases and never touches Docker directly,
which is what keeps the lease model testable without a daemon. ``PoolHandler``
serves the bearer-authenticated lease API over HTTP and ``main()`` is the
executable entry point.
"""

from __future__ import annotations

import argparse
import hmac
import json
import os
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

# Image and container contract. Every value the browser image and the daemon
# rely on is pinned here; change the image and these together.
DEFAULT_IMAGE = "ocean-browser:latest"
MEMORY_LIMIT = "2g"
CPU_LIMIT = "1.5"
CDP_PORT = 9222
VNC_PORT = 6080
JOB_LABEL = "agentsworld.job"
SESSION_LABEL = "ocean.browser-pool.session"
NAME_PREFIX = "ocean-browser-"
VOLUME_PREFIX = "ocean-browser-profile-"
DEFAULT_JOB = "ocean-browser-pool"
PROFILE_TARGET = "/profile"
PROFILE_ENV = "OCEAN_BROWSER_PROFILE"
HEADLESS_ENV = "OCEAN_BROWSER_HEADLESS"

# Pool policy defaults.
DEFAULT_MAX_SESSIONS = 20
DEFAULT_TTL_SECONDS = 30 * 60
DEFAULT_MIN_FREE_GB = 30
MIN_TOKEN_LENGTH = 16

# HTTP layer defaults.
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8765
MAX_BODY_BYTES = 64 * 1024
REQUEST_TIMEOUT_SECONDS = 30

BYTES_PER_GB = 1 << 30
SESSION_ID_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
TOKEN_PATTERN = re.compile(r"[A-Za-z0-9\-._~+/]+=*")  # RFC 6750 b64token
PORT_MAPPING = re.compile(r"([\d.]+):(\d+)->(\d+)/tcp")
LIST_FORMAT = '{{.ID}}\t{{.Label "%s"}}\t{{.Ports}}' % SESSION_LABEL


class PoolError(Exception):
    """A refusal carrying the status, code and message the layer above returns."""

    def __init__(self, status, code, message):
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message


class RuntimeUnavailable(PoolError):
    """The Docker runtime could not answer; the pool refuses closed with 503."""

    def __init__(self, message="docker runtime unavailable"):
        super().__init__(503, "runtime_unavailable", message)


@dataclass
class Container:
    """One browser container and the ephemeral loopback host ports it published."""

    session_id: str
    container_id: str
    cdp_port: int
    vnc_port: int


@dataclass
class Lease:
    """A session's right to its container until ``expires_at`` (epoch seconds).

    ``container`` is None while the launch is in flight; such a reservation
    counts against ``max_sessions`` but cannot be renewed or expired.
    """

    session_id: str
    created_at: float
    expires_at: float
    container: Container | None = None
    headful: bool = False


def volume_for(session_id):
    """Named Docker volume that holds the session's copied profile."""
    return VOLUME_PREFIX + session_id


def format_utc(epoch_seconds):
    """Render epoch seconds as an RFC 3339 UTC timestamp, e.g. 2026-12-20T01:44:00Z."""
    return datetime.fromtimestamp(epoch_seconds, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def require_token(token):
    """Return ``token`` when it is a well-formed bearer credential of at least MIN_TOKEN_LENGTH."""
    if not isinstance(token, str) or len(token) < MIN_TOKEN_LENGTH or not TOKEN_PATTERN.fullmatch(token):
        raise PoolError(500, "invalid_token", f"pool token must be at least {MIN_TOKEN_LENGTH} bearer characters")
    return token


def require_session_id(session_id):
    """Return ``session_id`` when it is safe to use in names, labels and filters."""
    if not isinstance(session_id, str) or not SESSION_ID_PATTERN.fullmatch(session_id):
        raise PoolError(400, "invalid_session", "session id must match [A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
    return session_id


def _nearest_existing(path):
    """Walk up to the closest existing ancestor so a VM data root still measures its backing disk."""
    path = Path(path)
    while not path.exists():
        path = path.parent
    return path


def _host_ports(ports):
    """Map ``{{.Ports}}`` text such as ``127.0.0.1:32768->9222/tcp`` to {container_port: host_port}."""
    return {int(container): int(host) for _, host, container in PORT_MAPPING.findall(ports)}


class DockerRuntime:
    """Runs the ``docker`` command line; the pool's only I/O boundary.

    ``command`` is the argv prefix, so ``("docker", "--context", "colima")``
    targets the same daemon the operator sees. ``job`` is the value of the
    ``agentsworld.job`` label that marks containers as this pool's. Failures
    surface as ``RuntimeUnavailable``; stderr is never copied into exception
    text.
    """

    def __init__(self, command=("docker",), image=DEFAULT_IMAGE, job=DEFAULT_JOB, timeout=120.0):
        self.command = tuple(command)
        self.image = image
        self.job = job
        self.timeout = timeout

    def run(self, *args, check=True):
        """Run ``docker <args>`` and return the CompletedProcess with text output."""
        command = [*self.command, *args]
        try:
            result = subprocess.run(
                command,
                capture_output=True,
                encoding="utf-8",
                errors="replace",
                timeout=self.timeout,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise RuntimeUnavailable(f"docker {args[0] if args else ''} could not run") from exc
        if check and result.returncode != 0:
            raise RuntimeUnavailable("docker " + " ".join(args[:2]) + f" exited {result.returncode}")
        return result

    # Container contract -----------------------------------------------------

    def run_args(self, session_id, headful):
        """Exact ``docker run`` arguments (after the command prefix) for one browser.

        Loopback-only ephemeral host ports, no host mounts: the profile is a
        named volume populated by copy, never a bind mount.
        """
        return [
            "run", "--detach",
            "--name", NAME_PREFIX + session_id,
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            "--memory", MEMORY_LIMIT,
            "--cpus", CPU_LIMIT,
            "--publish", f"127.0.0.1::{CDP_PORT}",
            "--publish", f"127.0.0.1::{VNC_PORT}",
            "--env", f"{PROFILE_ENV}={PROFILE_TARGET}",
            "--env", f"{HEADLESS_ENV}={'0' if headful else '1'}",
            "--mount", f"type=volume,source={volume_for(session_id)},target={PROFILE_TARGET}",
            self.image,
        ]

    def _seed_args(self, session_id):
        """A throwaway, labelled container that only holds the volume for ``docker cp``."""
        return [
            "create",
            "--name", f"{NAME_PREFIX}seed-{session_id}",
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            "--mount", f"type=volume,source={volume_for(session_id)},target={PROFILE_TARGET}",
            self.image,
        ]

    def _seed(self, session_id, seed_profile):
        """Copy the seed profile directory into the session volume; the host copy is never mounted."""
        helper = self.run(*self._seed_args(session_id)).stdout.strip()
        try:
            self.run("cp", f"{seed_profile}/.", f"{helper}:{PROFILE_TARGET}")
        finally:
            self.run("rm", "--force", helper, check=False)

    def _host_port(self, container_id, container_port):
        text = self.run("port", container_id, f"{container_port}/tcp").stdout
        for line in text.splitlines():
            host_port = line.rsplit(":", 1)[-1]
            if host_port.isdigit():
                return int(host_port)
        raise RuntimeUnavailable(f"no host port published for {container_port}/tcp")

    def create(self, session_id, headful, seed_profile=None):
        """Create the session volume, copy the seed profile in, start the browser.

        Any failure after the volume exists tears the session down before it
        propagates, so a failed launch leaves neither container nor volume.
        """
        volume = volume_for(session_id)
        self.run("volume", "create", volume)
        try:
            if seed_profile is not None:
                self._seed(session_id, seed_profile)
            container_id = self.run(*self.run_args(session_id, headful)).stdout.strip()
            if not container_id:
                raise RuntimeUnavailable("docker run returned no container id")
            return Container(
                session_id,
                container_id,
                self._host_port(container_id, CDP_PORT),
                self._host_port(container_id, VNC_PORT),
            )
        except Exception:
            self.discard(session_id)
            raise

    def discard(self, session_id):
        """Best-effort teardown by session name after a failed launch; never raises."""
        try:
            self.run("rm", "--force", NAME_PREFIX + session_id, check=False)
            self.run("volume", "rm", volume_for(session_id), check=False)
        except PoolError:
            pass

    def _volume_exists(self, volume):
        text = self.run("volume", "ls", "--filter", f"name={volume}", "--format", "{{.Name}}").stdout
        return volume in text.split()

    def remove(self, container):
        """Remove the container and its volume; succeed only once the volume is confirmed gone."""
        volume = volume_for(container.session_id)
        self.run("rm", "--force", container.container_id, check=False)
        self.run("volume", "rm", volume, check=False)
        if self._volume_exists(volume):
            raise RuntimeUnavailable(f"volume {volume} still present after removal")

    def list_containers(self):
        """Every container carrying this pool's job and session labels, with its published host ports."""
        text = self.run(
            "ps", "--all",
            "--filter", f"label={SESSION_LABEL}",
            "--filter", f"label={JOB_LABEL}={self.job}",
            "--format", LIST_FORMAT,
        ).stdout
        records = []
        for line in text.splitlines():
            fields = line.split("\t")
            if len(fields) != 3:
                continue
            container_id, session_id, ports = fields
            host = _host_ports(ports)
            records.append(Container(session_id, container_id, host.get(CDP_PORT, 0), host.get(VNC_PORT, 0)))
        return records

    def disk_free_gb(self):
        """Free space in GiB on the disk backing the daemon's data root.

        ``docker info`` names the data root as the daemon sees it. On a
        VM-backed context (colima, Docker Desktop) that path does not exist on
        the host, so the nearest existing ancestor is measured: the host disk
        that holds the VM disk image.
        """
        data_root = self.run("info", "--format", "{{.DockerRootDir}}").stdout.strip()
        if not data_root:
            raise RuntimeUnavailable("docker reported no data root")
        try:
            return shutil.disk_usage(_nearest_existing(data_root)).free / BYTES_PER_GB
        except OSError as exc:
            raise RuntimeUnavailable("free disk space could not be measured") from exc


class PoolService:
    """Leases browsers from a runtime; the runtime is its only I/O."""

    def __init__(self, runtime, token, seed_root, max_sessions=DEFAULT_MAX_SESSIONS,
                 ttl_seconds=DEFAULT_TTL_SECONDS, min_free_gb=DEFAULT_MIN_FREE_GB, clock=time.time):
        self._runtime = runtime
        self._token = require_token(token)
        self._seed_root = Path(seed_root).resolve()
        self.max_sessions = max_sessions
        self.ttl_seconds = ttl_seconds
        self.min_free_gb = min_free_gb
        self._clock = clock
        self._lock = threading.RLock()
        self._leases = {}
        self._draining = False

    # Access and seeds -------------------------------------------------------

    def authorize(self, header):
        """Return True when ``header`` is ``Bearer <token>`` matching the pool token."""
        scheme, _, credential = header.strip().partition(" ") if isinstance(header, str) else ("", "", "")
        if scheme.lower() != "bearer":
            raise PoolError(401, "unauthorized", "bearer token required")
        if not hmac.compare_digest(credential.strip().encode("utf-8"), self._token.encode("utf-8")):
            raise PoolError(401, "unauthorized", "invalid bearer token")
        return True

    def resolve_seed(self, seed_profile):
        """Return the seed directory when it exists inside ``--seed-root``; refuse anything else."""
        if not isinstance(seed_profile, (str, os.PathLike)):
            raise PoolError(400, "invalid_seed", "seed profile must be a directory path")
        try:
            candidate = Path(seed_profile).resolve(strict=True)
        except (OSError, RuntimeError, ValueError) as exc:
            raise PoolError(400, "invalid_seed", "seed profile not found") from exc
        if not candidate.is_dir():
            raise PoolError(400, "invalid_seed", "seed profile must be a directory")
        if candidate != self._seed_root and not candidate.is_relative_to(self._seed_root):
            raise PoolError(403, "seed_outside_root", "seed profile must be inside the seed root")
        return str(candidate)

    # Leases -----------------------------------------------------------------

    def lease(self, session_id):
        """The session's lease, or None when it holds none."""
        with self._lock:
            return self._leases.get(session_id)

    def leases(self):
        """Snapshot of every live lease, including in-flight reservations."""
        with self._lock:
            return list(self._leases.values())

    def acquire(self, session_id, seed_profile=None, headful=False):
        """Lease a browser for ``session_id``: reserved first, then launched.

        Reservations count against ``max_sessions`` and the disk floor is
        checked before anything is created. A failed launch frees its
        reservation; a session released mid-launch has its late container
        removed instead of leaked.
        """
        require_session_id(session_id)
        seed = self.resolve_seed(seed_profile) if seed_profile is not None else None
        self.expire_idle()
        with self._lock:
            if self._draining:
                raise PoolError(503, "draining", "pool is draining")
            if session_id in self._leases:
                raise PoolError(409, "session_exists", "session already holds a lease")
            if len(self._leases) >= self.max_sessions:
                raise PoolError(429, "capacity_reached", f"pool already holds {self.max_sessions} sessions")
            free_gb = self._disk_free_gb()
            if free_gb < self.min_free_gb:
                raise PoolError(507, "low_disk", f"{free_gb:.1f} GB free is below the {self.min_free_gb} GB floor")
            self._leases[session_id] = Lease(session_id, 0.0, 0.0, None, bool(headful))
        try:
            container = self._runtime.create(session_id, bool(headful), seed)
        except Exception as exc:
            with self._lock:
                self._leases.pop(session_id, None)
            if isinstance(exc, PoolError):
                raise
            raise RuntimeUnavailable("browser launch failed") from exc
        with self._lock:
            lease = self._leases.get(session_id)
            if lease is not None:
                lease.container = container
                lease.created_at = self._clock()
                lease.expires_at = lease.created_at + self.ttl_seconds
                return lease
        self._remove(container)
        raise PoolError(503, "launch_aborted", "session was released during launch")

    def renew(self, session_id):
        """Extend the session's lease by the TTL from now; 404 once it has lapsed."""
        self.expire_idle()
        with self._lock:
            lease = self._leases.get(session_id)
            if lease is None or lease.container is None:
                raise PoolError(404, "not_found", "no live lease for session")
            lease.expires_at = self._clock() + self.ttl_seconds
            return lease

    def release(self, session_id):
        """End the session's lease and remove its container; 404 when it holds none."""
        with self._lock:
            lease = self._leases.pop(session_id, None)
        if lease is None:
            raise PoolError(404, "not_found", "no lease for session")
        if lease.container is not None:
            self._remove(lease.container)
        return lease

    def expire_idle(self):
        """Remove every lease whose container outlived its TTL; returns how many expired."""
        with self._lock:
            expired = self._expire_locked()
            failure = None
            for lease in expired:
                try:
                    self._remove(lease.container)
                except PoolError as exc:
                    failure = failure or exc
            if failure is not None:
                raise failure
            return len(expired)

    def reconcile(self):
        """Remove pool containers no lease owns; returns how many were removed."""
        with self._lock:
            removed = 0
            for container in self._runtime.list_containers():
                if container.session_id not in self._leases:
                    self._remove(container)
                    removed += 1
            return removed

    def drain(self):
        """Refuse new leases, release every lease and remove every pool container."""
        with self._lock:
            self._draining = True
            leases = list(self._leases.values())
            self._leases.clear()
        for lease in leases:
            if lease.container is not None:
                self._remove(lease.container)
        return len(leases) + self.reconcile()

    def health(self):
        """Capacity and runtime summary; never raises."""
        with self._lock:
            draining, sessions = self._draining, len(self._leases)
        try:
            free_gb = float(self._disk_free_gb())
        except PoolError:
            free_gb = None
        if draining:
            status = "draining"
        elif free_gb is None:
            status = "unavailable"
        elif free_gb < self.min_free_gb:
            status = "low_disk"
        else:
            status = "ok"
        return {
            "status": status,
            "runtime": "unavailable" if free_gb is None else "available",
            "sessions": sessions,
            "max_sessions": self.max_sessions,
            "free_gb": free_gb,
            "min_free_gb": self.min_free_gb,
            "draining": draining,
        }

    # Internals --------------------------------------------------------------

    def _expire_locked(self):
        """Drop leases whose container outlived its TTL and return them for removal. Caller holds the lock."""
        now = self._clock()
        expired = [lease for lease in self._leases.values() if lease.container is not None and lease.expires_at <= now]
        for lease in expired:
            del self._leases[lease.session_id]
        return expired

    def _remove(self, container):
        try:
            self._runtime.remove(container)
        except PoolError:
            raise
        except Exception as exc:
            raise RuntimeUnavailable("container removal failed") from exc

    def _disk_free_gb(self):
        """Free disk in GB, or RuntimeUnavailable when the runtime cannot say (refuse closed)."""
        try:
            return float(self._runtime.disk_free_gb())
        except PoolError:
            raise
        except Exception as exc:
            raise RuntimeUnavailable("free disk space could not be measured") from exc


# HTTP layer ---------------------------------------------------------------------


class MethodNotAllowed(PoolError):
    """405 for a known path; ``allowed`` becomes the Allow header."""

    def __init__(self, allowed):
        super().__init__(405, "method_not_allowed", f"use {allowed}")
        self.allowed = allowed


def _url_host(host):
    """Bracket an IPv6 literal so it can sit in a URL authority."""
    return f"[{host}]" if ":" in host and not host.startswith("[") else host


class PoolHandler(BaseHTTPRequestHandler):
    """The lease API. Every endpoint, ``/health`` included, requires the bearer token.

    HTTP/1.1 keep-alive is on, so every response carries Content-Length and a
    request whose body cannot be consumed exactly is answered with
    ``Connection: close`` instead of leaving the stream out of sync.
    """

    protocol_version = "HTTP/1.1"
    server_version = "ocean-browser-pool"
    sys_version = ""
    timeout = REQUEST_TIMEOUT_SECONDS

    def setup(self):
        super().setup()
        # Headers and body go out as two writes; without this Nagle holds the body for the peer's delayed ACK.
        self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def do_GET(self):
        self.route("GET")

    def do_POST(self):
        self.route("POST")

    def do_DELETE(self):
        self.route("DELETE")

    def do_PUT(self):
        self.route("PUT")

    def do_PATCH(self):
        self.route("PATCH")

    def do_OPTIONS(self):
        self.route("OPTIONS")

    def do_HEAD(self):
        self.route("HEAD")

    def log_message(self, format, *args):  # noqa: A002 - BaseHTTPRequestHandler signature
        if getattr(self.server, "log_requests", True):
            super().log_message(format, *args)

    def send_json(self, status, body, close=False, headers=()):
        """Write one JSON response; ``close`` ends the connection after it."""
        payload = json.dumps(body, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        for name, value in headers:
            self.send_header(name, value)
        if close:
            self.send_header("Connection", "close")
            self.close_connection = True
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(payload)

    def send_error_json(self, status, code, message, close=False, headers=()):
        self.send_json(status, {"error": code, "message": message}, close=close, headers=headers)

    def read_body(self):
        """The request body, bounded to MAX_BODY_BYTES; None once a response has been sent."""
        if self.headers.get("Transfer-Encoding"):
            self.send_error_json(400, "unsupported_encoding", "send a Content-Length body", close=True)
            return None
        lengths = self.headers.get_all("Content-Length") or ["0"]
        raw = lengths[0].strip() or "0"
        if len(lengths) != 1 or not (raw.isascii() and raw.isdigit()):
            self.send_error_json(400, "invalid_length", "Content-Length must be a non-negative integer", close=True)
            return None
        length = int(raw)
        if length > MAX_BODY_BYTES:
            self.send_error_json(413, "body_too_large", f"request body exceeds {MAX_BODY_BYTES} bytes", close=True)
            return None
        try:
            body = self.rfile.read(length) if length else b""
        except OSError:
            body = None
        if body is None or len(body) != length:
            self.close_connection = True
            return None
        return body

    def route(self, method):
        """Bound and drain the body, authorize, then dispatch on path and method."""
        body = self.read_body()
        if body is None:
            return
        service = self.server.service
        try:
            service.authorize(self.headers.get("Authorization"))
            parts = urlsplit(self.path).path.split("/")[1:]
            if parts == ["health"]:
                self.allow(method, "GET")
                self.send_json(200, service.health())
            elif parts == ["sessions"]:
                self.allow(method, "POST")
                self.create_session(service, body)
            elif len(parts) == 2 and parts[0] == "sessions":
                self.allow(method, "DELETE")
                service.release(require_session_id(parts[1]))
                self.send_json(200, {"session_id": parts[1], "status": "released"})
            elif len(parts) == 3 and parts[0] == "sessions" and parts[2] == "renew":
                self.allow(method, "POST")
                lease = service.renew(require_session_id(parts[1]))
                self.send_json(200, {"session_id": lease.session_id, "expires_at": format_utc(lease.expires_at)})
            else:
                raise PoolError(404, "not_found", "no such endpoint")
        except PoolError as exc:
            headers = []
            if exc.status == 401:
                headers.append(("WWW-Authenticate", "Bearer"))
            if isinstance(exc, MethodNotAllowed):
                headers.append(("Allow", exc.allowed))
            self.send_error_json(exc.status, exc.code, exc.message, headers=headers)
        except Exception:  # noqa: BLE001 - never leak internals to the caller
            self.log_error("unhandled error serving %s %s", method, urlsplit(self.path).path)
            self.send_error_json(500, "internal_error", "internal error")

    @staticmethod
    def allow(method, allowed):
        if method != allowed:
            raise MethodNotAllowed(allowed)

    def create_session(self, service, body):
        try:
            request = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise PoolError(400, "invalid_json", "body must be a JSON object") from exc
        if not isinstance(request, dict):
            raise PoolError(400, "invalid_json", "body must be a JSON object")
        session_id = require_session_id(request.get("session_id"))
        headful = request.get("headful", False)
        if not isinstance(headful, bool):
            raise PoolError(400, "invalid_headful", "headful must be a boolean")
        lease = service.acquire(session_id, request.get("seed_profile"), headful)
        host = _url_host(self.server.advertise_host)
        self.send_json(201, {
            "cdp_ws_url": f"ws://{host}:{lease.container.cdp_port}",
            "vnc_url": f"http://{host}:{lease.container.vnc_port}/vnc.html",
            "expires_at": format_utc(lease.expires_at),
        })


class PoolHTTPServer(ThreadingHTTPServer):
    """Binds ``address`` to ``service``; URLs in lease replies name ``advertise_host``."""

    daemon_threads = True

    def __init__(self, address, service, advertise_host=None, log_requests=True):
        self.service = service
        self.log_requests = log_requests
        host = address[0]
        if ":" in host:
            self.address_family = socket.AF_INET6
        self.advertise_host = advertise_host or (host if host not in ("", "0.0.0.0", "::") else DEFAULT_HOST)
        super().__init__(address, PoolHandler)


def _log(message):
    print(f"ocean-browser-pool: {message}", file=sys.stderr, flush=True)


def _sweep(service, stop, interval):
    """Expire idle leases every ``interval`` seconds until ``stop`` is set; never dies on a failure."""
    while not stop.wait(interval):
        try:
            service.expire_idle()
        except PoolError as exc:
            _log(f"idle sweep failed: {exc.message}")
        except Exception:  # noqa: BLE001 - keep sweeping
            _log("idle sweep failed")


def serve(server, sweep_seconds=60):
    """Serve until SIGINT or SIGTERM, then stop the sweeper and drain the pool; returns an exit code."""
    stop = threading.Event()
    sweeper = threading.Thread(target=_sweep, args=(server.service, stop, sweep_seconds), daemon=True)

    def on_signal(signum, _frame):
        _log(f"signal {signum}: draining")
        threading.Thread(target=server.shutdown, daemon=True).start()

    previous = {sig: signal.signal(sig, on_signal) for sig in (signal.SIGINT, signal.SIGTERM)}
    status = 0
    try:
        sweeper.start()
        server.serve_forever()
    finally:
        stop.set()
        sweeper.join()
        try:
            server.service.drain()
        except PoolError as exc:
            _log(f"drain failed: {exc.message}")
            status = 1
        server.server_close()
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    return status


def main(argv=None):
    env = os.environ
    parser = argparse.ArgumentParser(description="Lease containerised browsers over a bearer-authenticated HTTP API.")
    parser.add_argument("--host", default=env.get("OCEAN_BROWSER_POOL_HOST", DEFAULT_HOST))
    parser.add_argument("--port", type=int, default=env.get("OCEAN_BROWSER_POOL_PORT", str(DEFAULT_PORT)))
    parser.add_argument("--token", default=env.get("OCEAN_BROWSER_POOL_TOKEN"))
    parser.add_argument("--max-sessions", type=int, default=DEFAULT_MAX_SESSIONS)
    parser.add_argument("--ttl-seconds", type=int, default=DEFAULT_TTL_SECONDS)
    parser.add_argument("--min-free-gb", type=float, default=DEFAULT_MIN_FREE_GB)
    parser.add_argument("--image", default=DEFAULT_IMAGE)
    parser.add_argument("--docker", default="docker", help="docker command prefix, e.g. 'docker --context colima'")
    parser.add_argument("--advertise-host", default=env.get("OCEAN_BROWSER_POOL_ADVERTISE_HOST"))
    parser.add_argument("--seed-root", default=env.get("OCEAN_BROWSER_POOL_SEED_ROOT",
                                                       str(Path.home() / ".ocean" / "browser-pool" / "seeds")))
    parser.add_argument("--job-label", default=env.get("AGENTSWORLD_JOB") or DEFAULT_JOB)
    args = parser.parse_args(argv)
    try:
        token = require_token(args.token)
    except PoolError as exc:
        parser.error(f"--token / OCEAN_BROWSER_POOL_TOKEN: {exc.message}")
    docker = shlex.split(args.docker)
    if not docker:
        parser.error("--docker must name a command")

    runtime = DockerRuntime(docker, image=args.image, job=args.job_label)
    service = PoolService(runtime, token, args.seed_root, max_sessions=args.max_sessions,
                          ttl_seconds=args.ttl_seconds, min_free_gb=args.min_free_gb)
    try:
        server = PoolHTTPServer((args.host, args.port), service, args.advertise_host)
    except OSError as exc:
        _log(f"cannot bind {args.host}:{args.port}: {exc.strerror or exc}")
        return 1
    try:
        removed = service.reconcile()
    except PoolError as exc:
        _log(f"runtime unreachable: {exc.message}")
        server.server_close()
        return 1
    host, port = server.server_address[:2]
    _log(f"listening on {_url_host(host)}:{port} (removed {removed} orphaned containers)")
    return serve(server)


if __name__ == "__main__":
    sys.exit(main())
