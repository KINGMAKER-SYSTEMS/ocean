#!/usr/bin/env python3
"""Browser-pool session service: lease one Docker browser container per session.

Std-lib only. The daemon's remote-browser backend leases CDP and noVNC
endpoints from this pool; Docker is reached through a small runtime abstraction
so the behaviour is testable without Docker (test_pool_service.py uses a
FakeRuntime).
"""

import argparse
import hmac
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from urllib.request import urlopen

DEFAULT_IMAGE = "ocean-browser:latest"
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8765
DEFAULT_MAX_SESSIONS = 20
DEFAULT_TTL_SECONDS = 30 * 60
DEFAULT_MIN_FREE_GB = 30
DEFAULT_JOB_LABEL = "ocean-browser-pool"
JOB_LABEL = "agentsworld.job"
SESSION_LABEL = "ocean.browser-pool.session"
NAME_PREFIX = "ocean-browser-"
MEMORY_LIMIT = "2g"
CPU_LIMIT = "1.5"
PROFILE_PATH = "/profile"
PROFILE_ENV = f"OCEAN_BROWSER_PROFILE={PROFILE_PATH}"
CDP_PORT = 9222
VNC_PORT = 6080
HEADFUL_ENV = "OCEAN_BROWSER_HEADFUL=1"
SESSION_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
CONTAINER_ID = re.compile(r"[0-9a-f]{12,64}")
MAX_BODY_BYTES = 64 * 1024
MIN_TOKEN_LENGTH = 16


class PoolError(Exception):
    """A refusal the HTTP layer maps onto a status and an error code."""

    def __init__(self, status, code, message):
        super().__init__(message)
        self.status, self.code, self.message = status, code, message

    def body(self):
        return {"error": self.code, "message": self.message}


class RuntimeUnavailable(Exception):
    """The container runtime failed or cannot be reached."""


def volume_for(session_id):
    return f"{NAME_PREFIX}{session_id}-profile"


def format_utc(epoch_seconds):
    return datetime.fromtimestamp(epoch_seconds, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


@dataclass(frozen=True)
class Container:
    session_id: str
    container_id: str
    volume: str
    cdp_ws_url: str = ""
    vnc_url: str = ""


@dataclass
class Lease:
    container: Container
    expires_at: float
    busy: bool = False  # its removal, or an expired renewal's cleanup, is in progress


class DockerRuntime:
    """Containers through the `docker` CLI as argv lists (Docker Desktop,
    Colima's context, any `DOCKER_HOST`); stderr is never surfaced. Ports are
    published on `advertise_host`, the address lease URLs name: loopback for a
    local daemon, the pool's Tailscale address for a remote one. CDP and noVNC
    are unauthenticated, so never advertise a public address."""

    def __init__(self, image=DEFAULT_IMAGE, job_label=DEFAULT_JOB_LABEL, docker=None,
                 advertise_host=DEFAULT_HOST, timeout=120):
        self.image = image
        self.job_label = job_label
        self.docker = shlex.split(docker or os.environ.get("OCEAN_BROWSER_POOL_DOCKER", "docker"))
        self.advertise_host = advertise_host
        self.timeout = timeout

    def run(self, *args, check=True):
        try:
            result = subprocess.run(
                [*self.docker, *args], capture_output=True, text=True, timeout=self.timeout
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise RuntimeUnavailable(f"docker {args[0]} failed: {type(exc).__name__}") from None
        if check and result.returncode:
            raise RuntimeUnavailable(f"docker {args[0]} exited {result.returncode}")
        return result.stdout.strip()

    def run_args(self, session_id, headful):
        """`docker create` arguments pinning the image contract: one container
        per session, resource caps, labelled, named volume only, ephemeral
        ports for CDP 9222 and noVNC 6080 on the advertised address."""
        args = [
            "create", "--name", f"{NAME_PREFIX}{session_id}",
            "--label", f"{JOB_LABEL}={self.job_label}",
            "--label", f"{SESSION_LABEL}={session_id}",
            "--memory", MEMORY_LIMIT,
            "--cpus", CPU_LIMIT,
            "--volume", f"{volume_for(session_id)}:{PROFILE_PATH}",
            "--env", PROFILE_ENV,
            "--publish", f"{self.advertise_host}::{CDP_PORT}",
            "--publish", f"{self.advertise_host}::{VNC_PORT}",
        ]
        if headful:
            args += ["--env", HEADFUL_ENV]
        return [*args, self.image]

    def endpoint(self, port, scheme="http", path=""):
        host = f"[{self.advertise_host}]" if ":" in self.advertise_host else self.advertise_host
        return f"{scheme}://{host}:{port}{path}"

    def host_port(self, container_id, port):
        output = self.run("port", container_id, f"{port}/tcp")
        return output.splitlines()[-1].strip().rpartition(":")[2] if output else ""

    def cdp_ws_url(self, host_port, attempts=20, delay=0.5):
        """`webSocketDebuggerUrl` from the container's /json/version, waiting
        briefly for the browser to start listening; rebuilt on the advertised
        endpoint so the leasing daemon can reach it."""
        for attempt in range(attempts):
            try:
                with urlopen(self.endpoint(host_port, path="/json/version"), timeout=5) as response:
                    body = json.loads(response.read(MAX_BODY_BYTES))
            except (OSError, ValueError) as exc:
                if attempt + 1 == attempts:
                    raise RuntimeUnavailable(f"CDP /json/version failed: {type(exc).__name__}") from None
                time.sleep(delay)
                continue
            url = body.get("webSocketDebuggerUrl") if isinstance(body, dict) else None
            if not isinstance(url, str) or not url.startswith("ws://"):
                raise RuntimeUnavailable("CDP /json/version has no webSocketDebuggerUrl")
            return self.endpoint(host_port, "ws", urlsplit(url).path)
        raise RuntimeUnavailable("CDP /json/version did not answer")

    def create(self, session_id, headful, seed_profile):
        """Create the container stopped, copy the seed into its profile volume,
        then start the browser, so it never initialises an empty profile over
        the requested data. A failure discards the named container and volume,
        so a failed launch never blocks the session id."""
        container_id = ""
        try:
            container_id = self.run(*self.run_args(session_id, headful))
            if not CONTAINER_ID.fullmatch(container_id):
                raise RuntimeUnavailable("docker create did not return a container id")
            if seed_profile:
                self.run("cp", f"{seed_profile}/.", f"{container_id}:{PROFILE_PATH}")  # copied, never mounted
            self.run("start", container_id)
            cdp_port, vnc_port = self.host_port(container_id, CDP_PORT), self.host_port(container_id, VNC_PORT)
            if not (cdp_port.isdigit() and vnc_port.isdigit()):
                raise RuntimeUnavailable("docker port did not report the published ports")
            return Container(session_id, container_id, volume_for(session_id), self.cdp_ws_url(cdp_port),
                             self.endpoint(vnc_port, path="/vnc.html"))
        except RuntimeUnavailable:
            try:
                self.remove(Container(session_id, container_id or f"{NAME_PREFIX}{session_id}", volume_for(session_id)))
            except RuntimeUnavailable:
                pass  # stays labelled for the next reconcile()
            raise

    def remove(self, container):
        """Idempotent, and fails unless the volume is confirmed gone, so a
        lease is never forgotten while its profile data remains."""
        self.run("rm", "-f", container.container_id, check=False)
        try:
            self.run("volume", "rm", container.volume)
        except RuntimeUnavailable:
            if self.run("volume", "inspect", container.volume, check=False):
                raise

    def list_containers(self):
        """Containers (running or not) carrying this pool's job and session
        labels, with full IDs so they compare with `docker create`."""
        output = self.run(
            "ps", "-a", "--no-trunc", "--filter", f"label={JOB_LABEL}={self.job_label}",
            "--filter", f"label={SESSION_LABEL}", "--format", '{{.ID}}\t{{.Label "%s"}}' % SESSION_LABEL,
        )
        return [
            Container(session_id, container_id, volume_for(session_id))
            for container_id, _, session_id in (line.partition("\t") for line in output.splitlines())
            if CONTAINER_ID.fullmatch(container_id) and SESSION_ID.fullmatch(session_id)
        ]

    def disk_free_gb(self):
        """Free space on the runtime's data filesystem, measured inside a
        throwaway container so Colima and remote Docker hosts report correctly."""
        output = self.run("run", "--rm", "--label", f"{JOB_LABEL}={self.job_label}",
                          "--entrypoint", "df", self.image, "-Pk", "/")
        for line in output.splitlines()[1:]:
            fields = line.split()
            if len(fields) >= 6 and fields[-1] == "/":
                return int(fields[3]) * 1024 / 1e9
        raise RuntimeUnavailable("disk probe returned no root filesystem")


class PoolService:
    """Lease bookkeeping over any runtime with create/remove/list_containers/
    disk_free_gb. The lock guards only the tables: every Docker call runs
    outside it, so a slow launch never blocks another session's renewal,
    release or health request."""

    def __init__(self, runtime, token, max_sessions=DEFAULT_MAX_SESSIONS, ttl_seconds=DEFAULT_TTL_SECONDS,
                 min_free_gb=DEFAULT_MIN_FREE_GB, seed_root=None, clock=time.time):
        if not token:
            raise ValueError("a bearer token is required")
        self.runtime = runtime
        self.token = token
        self.max_sessions = max_sessions
        self.ttl_seconds = ttl_seconds
        self.min_free_gb = min_free_gb
        self.seed_root = os.path.realpath(seed_root) if seed_root else None
        self.clock = clock
        self.lock = threading.RLock()
        self.sessions = {}
        self.pending = set()  # launches in flight; counted toward the cap
        self.draining = False

    def authorize(self, header):
        scheme, _, credentials = (header or "").partition(" ")
        return (scheme.lower() == "bearer"
                and hmac.compare_digest(credentials.strip().encode(), self.token.encode()))

    def resolve_seed(self, seed_profile):
        """Seeds come from the operator-managed profile root only; comparing
        real paths rejects `..` and symlink escapes."""
        if not isinstance(seed_profile, str) or not seed_profile:
            raise PoolError(400, "invalid_seed_profile", "seed_profile must be a directory")
        if not self.seed_root:
            raise PoolError(403, "seed_profile_forbidden", "no seed profile root is configured")
        candidate = os.path.realpath(os.path.join(self.seed_root, seed_profile))
        if candidate != self.seed_root and not candidate.startswith(self.seed_root + os.sep):
            raise PoolError(403, "seed_profile_forbidden", "seed_profile must be inside the profile root")
        if not os.path.isdir(candidate):
            raise PoolError(400, "invalid_seed_profile", "seed_profile is not a directory")
        return candidate

    def acquire(self, session_id, seed_profile=None, headful=False):
        if not isinstance(session_id, str) or not SESSION_ID.fullmatch(session_id):
            raise PoolError(400, "invalid_session_id", "session_id must match [A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
        seed = self.resolve_seed(seed_profile) if seed_profile is not None else None
        if not isinstance(headful, bool):
            raise PoolError(400, "invalid_headful", "headful must be true or false")
        self.expire_idle()
        with self.lock:  # reserve capacity only; the launch itself runs unlocked
            if self.draining:
                raise PoolError(503, "pool_draining", "the pool is shutting down")
            if session_id in self.sessions or session_id in self.pending:
                raise PoolError(409, "session_exists", f"session {session_id} is already leased")
            if len(self.sessions) + len(self.pending) >= self.max_sessions:
                raise PoolError(409, "pool_full", f"pool is at its cap of {self.max_sessions} sessions")
            self.pending.add(session_id)
        try:
            free_gb = self.runtime.disk_free_gb()  # never leases blind
            if free_gb < self.min_free_gb:
                raise PoolError(503, "low_disk", f"runtime has {free_gb:.1f} GB free; {self.min_free_gb:g} GB required")
            container = self.runtime.create(session_id, headful, seed)
        except RuntimeUnavailable as exc:
            raise PoolError(503, "runtime_unavailable", str(exc)) from None
        finally:
            with self.lock:
                self.pending.discard(session_id)
        lease = Lease(container, self.clock() + self.ttl_seconds)
        with self.lock:
            self.sessions[session_id] = lease
        return self._describe(lease)

    def renew(self, session_id):
        with self.lock:
            lease = self.sessions.get(session_id)
            if lease is not None and not lease.busy and lease.expires_at > self.clock():
                lease.expires_at = self.clock() + self.ttl_seconds
                return self._describe(lease)
            if lease is not None:
                lease.busy = True  # expired: it is cleaned up, never resurrected
        if lease is not None:
            self._remove(session_id)
        raise PoolError(404, "unknown_session", f"session {session_id} is not leased")

    def release(self, session_id):
        with self.lock:
            lease = self.sessions.get(session_id)
            if lease is None or lease.busy:
                raise PoolError(404, "unknown_session", f"session {session_id} is not leased")
            lease.busy = True
        error = self._remove(session_id)
        if error:
            raise PoolError(503, "runtime_unavailable", str(error))
        return {"session_id": session_id, "released": True}

    def expire_idle(self):
        """Release leases whose TTL passed. Removal runs outside the lock; a
        lease whose resources are not confirmed removed stays pending."""
        with self.lock:
            due = [sid for sid, lease in self.sessions.items()
                   if lease.expires_at <= self.clock() and not lease.busy]
            for sid in due:
                self.sessions[sid].busy = True
        return [sid for sid in due if self._remove(sid) is None]

    def _remove(self, session_id):
        """Remove a lease marked busy: None once its resources are confirmed
        gone, else the error, with the lease left in the table."""
        with self.lock:
            lease = self.sessions[session_id]
        try:
            self.runtime.remove(lease.container)
        except RuntimeUnavailable as exc:
            with self.lock:
                lease.busy = False
            return exc
        with self.lock:
            self.sessions.pop(session_id, None)

    def reconcile(self):
        """Remove labelled containers this pool does not lease: leftovers from
        an earlier process or a failed launch. A container leased meanwhile has
        a different ID, and a launch in flight is protected by its pending id."""
        with self.lock:
            known = {lease.container.container_id for lease in self.sessions.values()}
            pending = set(self.pending)
        try:
            orphans = [c for c in self.runtime.list_containers()
                       if c.container_id not in known and c.session_id not in pending]
        except RuntimeUnavailable as exc:
            raise PoolError(503, "runtime_unavailable", str(exc)) from None
        removed = []
        for container in orphans:
            try:
                self.runtime.remove(container)
                removed.append(container.session_id)
            except RuntimeUnavailable:
                continue  # retried by the next sweep
        return removed

    def drain(self):
        """Orderly shutdown: refuse new work and remove every lease. A lease
        whose removal fails stays in the table for the next start's reconcile()."""
        with self.lock:
            self.draining = True
            due = [sid for sid, lease in self.sessions.items() if not lease.busy]
            for sid in due:
                self.sessions[sid].busy = True
        return [sid for sid in due if self._remove(sid) is None]

    def health(self):
        with self.lock:
            return {"status": "ok", "sessions": len(self.sessions),
                    "max_sessions": self.max_sessions, "ttl_seconds": self.ttl_seconds}

    def _describe(self, lease):
        return {
            "session_id": lease.container.session_id,
            "cdp_ws_url": lease.container.cdp_ws_url,
            "vnc_url": lease.container.vnc_url,
            "expires_at": format_utc(lease.expires_at),
            "ttl_seconds": self.ttl_seconds,
        }


class PoolHandler(BaseHTTPRequestHandler):
    server_version = "OceanBrowserPool/1.0"
    protocol_version = "HTTP/1.1"
    timeout = 30  # a stalled body read cannot hold its thread forever

    @property
    def service(self):
        return self.server.service

    def send_json(self, status, body, close=False):
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        if close:  # an unread body would otherwise be parsed as the next request
            self.send_header("Connection", "close")
            self.close_connection = True
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        self.route("GET")

    def do_POST(self):
        self.route("POST")

    def do_DELETE(self):
        self.route("DELETE")

    def route(self, method):
        try:
            length = int(self.headers.get("Content-Length") or 0)
            if not 0 <= length <= MAX_BODY_BYTES:
                raise ValueError
        except ValueError:  # the body is not consumed, so end the connection
            return self.send_json(413, PoolError(413, "too_large", f"request body exceeds {MAX_BODY_BYTES} bytes").body(), close=True)
        try:
            if not self.service.authorize(self.headers.get("Authorization")):
                self.rfile.read(length)  # consume the body so keep-alive stays in sync
                return self.send_json(401, {"error": "unauthorized", "message": "Bearer token required"})
            parts = urlsplit(self.path).path.rstrip("/").split("/")
            body = self.rfile.read(length)  # every body is consumed, whatever the route
            if parts == ["", "sessions"]:
                if method != "POST":
                    raise PoolError(405, "method_not_allowed", "use POST")
                try:
                    request = json.loads(body) if body else {}
                except ValueError:
                    raise PoolError(400, "invalid_json", "request body must be JSON") from None
                if not isinstance(request, dict):
                    raise PoolError(400, "invalid_json", "request body must be a JSON object")
                return self.send_json(201, self.service.acquire(request.get("session_id"),
                                                                 request.get("seed_profile"),
                                                                 request.get("headful", False)))
            if parts == ["", "health"]:
                if method != "GET":
                    raise PoolError(405, "method_not_allowed", "use GET")
                return self.send_json(200, self.service.health())
            if len(parts) == 3 and parts[1] == "sessions":
                if method != "DELETE":
                    raise PoolError(405, "method_not_allowed", "use DELETE")
                return self.send_json(200, self.service.release(parts[2]))
            if len(parts) == 4 and parts[1] == "sessions" and parts[3] == "renew":
                if method != "POST":
                    raise PoolError(405, "method_not_allowed", "use POST")
                return self.send_json(200, self.service.renew(parts[2]))
            raise PoolError(404, "not_found", "unknown endpoint")
        except PoolError as error:
            self.send_json(error.status, error.body())
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as exc:  # never echo the exception: it may carry a path or token
            print(f"browser-pool handler failed: {type(exc).__name__}", file=sys.stderr, flush=True)
            self.send_json(500, {"error": "internal_error", "message": "unexpected server error"})


class PoolHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, service):
        super().__init__(address, PoolHandler)
        self.service = service


def require_token(token):
    if len(token) < MIN_TOKEN_LENGTH:
        raise ValueError(
            "a bearer token of at least "
            f"{MIN_TOKEN_LENGTH} characters is required (OCEAN_BROWSER_POOL_TOKEN or --token); "
            "generate one with: python3 -c 'import secrets; print(secrets.token_urlsafe(32))'"
        )
    return token


def _sweep(service, stop, interval):
    """Expired leases, then labelled orphans left by a failed launch."""
    while not stop.wait(interval):
        for operation in (service.expire_idle, service.reconcile):
            try:
                operation()
            except Exception as exc:
                print(f"browser-pool sweep failed: {type(exc).__name__}", file=sys.stderr, flush=True)


def serve(server, sweep_seconds=60):
    """Serve a bound pool. The listening socket is the pool's exclusive
    ownership of its labelled containers: startup reconciliation (run by the
    caller after binding) and shutdown cleanup never race a second pool."""
    service, stop = server.service, threading.Event()
    threading.Thread(target=_sweep, args=(service, stop, sweep_seconds), daemon=True,
                     name="browser-pool-sweeper").start()

    def terminate(signum, frame):
        threading.Thread(target=server.shutdown, daemon=True).start()

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, terminate)
    host, port = server.server_address[:2]
    print(f"browser pool on http://{host}:{port} ({service.max_sessions} slots, {service.ttl_seconds}s ttl)",
          file=sys.stderr, flush=True)
    try:
        server.serve_forever(poll_interval=0.5)
    finally:
        stop.set()
        server.server_close()  # stop accepting work
        service.drain()        # then remove the detached browsers


def main(argv=None):
    parser = argparse.ArgumentParser(description="Lease Docker browser containers per session.")
    add = parser.add_argument
    add("--host", default=os.environ.get("OCEAN_BROWSER_POOL_HOST", DEFAULT_HOST))
    add("--port", type=int, default=int(os.environ.get("OCEAN_BROWSER_POOL_PORT", DEFAULT_PORT)))
    add("--token", default=os.environ.get("OCEAN_BROWSER_POOL_TOKEN", ""),
        help="bearer token; default $OCEAN_BROWSER_POOL_TOKEN")
    add("--max-sessions", type=int, default=DEFAULT_MAX_SESSIONS)
    add("--ttl-seconds", type=int, default=DEFAULT_TTL_SECONDS)
    add("--min-free-gb", type=float, default=DEFAULT_MIN_FREE_GB)
    add("--image", default=DEFAULT_IMAGE)
    add("--docker", default=None,
        help="docker command prefix, e.g. 'docker --context colima'; default $OCEAN_BROWSER_POOL_DOCKER or docker")
    add("--advertise-host", default=os.environ.get("OCEAN_BROWSER_POOL_ADVERTISE_HOST", DEFAULT_HOST),
        help="address CDP and noVNC ports are published on and named in lease URLs; the pool's Tailscale "
             "address serves a remote daemon (default 127.0.0.1)")
    add("--seed-root", default=os.environ.get("OCEAN_BROWSER_POOL_SEED_ROOT"),
        help="operator-managed directory a seed_profile must be inside; seeds are refused without it")
    add("--job-label", default=os.environ.get("AGENTSWORLD_JOB", DEFAULT_JOB_LABEL),
        help="value for the agentsworld.job container label; cleanup is scoped to it")
    args = parser.parse_args(argv)
    try:
        token = require_token(args.token)
    except ValueError as error:
        parser.error(str(error))
    runtime = DockerRuntime(image=args.image, job_label=args.job_label, docker=args.docker,
                            advertise_host=args.advertise_host)
    service = PoolService(runtime, token, max_sessions=args.max_sessions, ttl_seconds=args.ttl_seconds,
                          min_free_gb=args.min_free_gb, seed_root=args.seed_root)
    try:
        server = PoolHTTPServer((args.host, args.port), service)  # bind before touching Docker
    except OSError as exc:
        print(f"browser pool cannot listen on {args.host}:{args.port}: {type(exc).__name__}", file=sys.stderr, flush=True)
        return 1
    try:
        service.reconcile()
    except PoolError as error:
        server.server_close()
        print(f"browser pool cannot reach the runtime: {error.message}", file=sys.stderr, flush=True)
        return 1
    serve(server)
    return 0


if __name__ == "__main__":
    sys.exit(main())
