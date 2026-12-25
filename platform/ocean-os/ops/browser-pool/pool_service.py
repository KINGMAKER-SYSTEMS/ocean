#!/usr/bin/env python3
"""Browser pool: the Docker runtime wrapper and the in-memory lease model.

The daemon's remote-browser backend leases a containerised browser from this
pool. ``DockerRuntime`` is the only code that talks to Docker, and it does so
through the ``docker`` command line so ``--context colima`` and friends work
unchanged. ``PoolService`` owns the leases and never touches Docker directly,
which is what keeps the lease model testable without a daemon. ``PoolHandler``
serves the bearer-authenticated lease API over HTTP and ``main()`` is the
executable entry point. ``session_document`` and ``PoolService.list_sessions``
build the documents it returns; ``gateway.py`` lets other machines reach a
box's CDP and noVNC without publishing them beyond the pool host's loopback.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import hmac
import ipaddress
import json
import os
import re
import secrets
import shlex
import shutil
import signal
import socket
import string
import subprocess
import sys
import threading
import time
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

# Image and container contract. Every value the browser image and the daemon
# rely on is pinned here; change the image and these together.
DEFAULT_IMAGE = "ocean-browser:latest"
MEMORY_LIMIT = "2g"
CPU_LIMIT = "1.5"
PIDS_LIMIT = "512"  # tasks (threads count): headful Chromium with a few tabs runs ~150-300; caps fork bombs
HOME_TMPFS = "/home/browser:rw,nosuid,nodev,size=256m,uid=1000,gid=1000,mode=0700"
# Every container the pool runs: no capabilities, no setuid escalation. The box runs as uid 1000 and binds
# only ports above 1024, so it needs no capability back.
HARDENING = ("--cap-drop", "ALL", "--security-opt", "no-new-privileges")
CDP_PORT = 9222
VNC_PORT = 6080
JOB_LABEL = "agentsworld.job"
SESSION_LABEL = "ocean.browser-pool.session"
NAME_PREFIX = "ocean-browser-"
VOLUME_PREFIX = "ocean-browser-profile-"
NETWORK_PREFIX = "ocean-browser-net-"
DEFAULT_JOB = "ocean-browser-pool"
PROFILE_TARGET = "/profile"
PROFILE_ENV = "OCEAN_BROWSER_PROFILE"
HEADLESS_ENV = "OCEAN_BROWSER_HEADLESS"
# The VNC passwords reach the container over ``docker exec`` stdin and land at
# this tmpfs path; the environment only carries the path, never a secret.
VNC_SECRETS_ENV = "OCEAN_BROWSER_VNC_SECRETS"
VNC_SECRETS_PATH = "/tmp/ocean-vnc-secrets"
# VNC authentication only uses the first 8 characters of a password.
VNC_PASSWORD_LENGTH = 8
VNC_PASSWORD_ALPHABET = string.ascii_letters + string.digits
VNC_PASSWORD_PATTERN = re.compile(r"[A-Za-z0-9]{%d}" % VNC_PASSWORD_LENGTH)
VIEW_ONLY_MARKER = "__BEGIN_VIEWONLY__"

# Pool policy defaults.
DEFAULT_MAX_SESSIONS = 20
DEFAULT_TTL_SECONDS = 30 * 60
DEFAULT_MIN_FREE_GB = 30
MIN_TOKEN_LENGTH = 16
BROWSER_UID = "1000:1000"  # the image's `browser` user (Dockerfile useradd --uid 1000)
DISK_CACHE_SECONDS = 30.0

# Isolation (B1). Pool networks come from a dedicated range and bridge-name
# prefix so the VM firewall can match them (`-i obp+`); see the LANE-REPORT /
# README "B1 contract". The probe proves boxes cannot reach the pool host.
NETWORK_SUBNET_PREFIX = "10.213"  # one /24 per network: 10.213.<n>.0/24
BRIDGE_PREFIX = "obp-"  # + 11 hex chars = 15, the Linux interface-name limit
NETWORK_CREATE_ATTEMPTS = 8
SHARED_SPACE = ipaddress.ip_network("100.64.0.0/10")  # carrier-grade NAT; Tailscale addresses
LIMA_HOST_GATEWAY = "192.168.5.2"  # Lima's host.lima.internal: the pool host's loopback, seen from the VM
ISOLATION_CHECK_SECONDS = 600
PROBE_CONNECT_SECONDS = 2
EGRESS_FIX_TIMEOUT_SECONDS = 60
# A cold VM boot takes about a minute; the limit only stops a hung start from blocking the pool forever.
RUNTIME_START_TIMEOUT_SECONDS = 600
RUNTIME_FAILURES_BEFORE_START = 3  # sweeps in a row the runtime did not answer
ANSWER_WAIT_SECONDS = 30  # how long Docker may take to answer once the VM is up
FORCE_STOP_SECONDS = 3600
# Touched at each forced stop. A file, because launchd restarts a service whose runtime stays down.
FORCE_STOP_STAMP = Path(__file__).resolve().parent / ".last-force-stop"
# The installer's lock: it sits next to the installed pool directory. An older one was left by a crash.
INSTALL_LOCK = Path(__file__).resolve().parent.parent / ".browser-pool-install-lock"
INSTALL_LOCK_STALE_SECONDS = 3600
EGRESS_CHECK_TARGET = "example.com:443"  # a public name a working box must resolve and reach
EGRESS_DNS_SECONDS = 8
# argv: <egress host:port> <target>...; prints "OPEN <target>" per reachable target, then one
# "EGRESS ok" or "EGRESS <reason>" line for the positive control (resolve the name, TCP connect).
PROBE_SCRIPT = """
import socket, sys, threading
egress, targets = sys.argv[1], sys.argv[2:]
for target in targets:
    host, _, port = target.rpartition(":")
    try:
        socket.create_connection((host.strip("[]"), int(port)), timeout=%(connect)d).close()
    except (OSError, ValueError):
        continue
    print("OPEN", target, flush=True)
host, _, port = egress.rpartition(":")
found = []
def resolve():
    try:
        found.extend(socket.getaddrinfo(host, int(port), socket.AF_INET, socket.SOCK_STREAM))
    except (OSError, ValueError) as exc:
        found.append(exc)
worker = threading.Thread(target=resolve, daemon=True)
worker.start()
worker.join(%(dns)d)
if not found:
    print("EGRESS dns_timeout", flush=True)
elif isinstance(found[0], Exception):
    print("EGRESS dns_failed", type(found[0]).__name__, flush=True)
else:
    try:
        socket.create_connection(found[0][4], timeout=%(egress)d).close()
        print("EGRESS ok", flush=True)
    except OSError as exc:
        print("EGRESS connect_failed", type(exc).__name__, flush=True)
""" % {"connect": PROBE_CONNECT_SECONDS, "egress": PROBE_CONNECT_SECONDS + 3, "dns": EGRESS_DNS_SECONDS}
DEFAULT_READY_SECONDS = 90.0
EXEC_HOST_GRACE_SECONDS = 5.0  # host-side kill of a `docker exec` this long after its in-box timeout

# HTTP layer defaults.
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8765
DEFAULT_GATEWAY_PORT = 8766  # gateway.py's default; kept here so main() needs no import to parse flags
MAX_BODY_BYTES = 64 * 1024
REQUEST_TIMEOUT_SECONDS = 30
REQUEST_READ_SECONDS = 30  # total time to receive one request (idle wait, head and body) before the socket is shut
SWEEP_JOIN_SECONDS = 10  # at shutdown, how long to wait for a running sweep before draining anyway
MAX_API_CONNECTIONS = 64  # concurrent API connections; more get 503 at once

BYTES_PER_GB = 1 << 30
SESSION_ID_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
TOKEN_PATTERN = re.compile(r"[A-Za-z0-9\-._~+/]+=*")  # RFC 6750 b64token
PORT_MAPPING = re.compile(r"([\d.]+):(\d+)->(\d+)/tcp")
LIST_FORMAT = '{{.ID}}\t{{.Label "%s"}}\t{{.State}}\t{{.Ports}}' % SESSION_LABEL
NETWORK_LIST_FORMAT = '{{.Name}}\t{{.Label "%s"}}' % SESSION_LABEL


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
    cdp_path: str = ""  # browser target Chromium reported once ready: /devtools/browser/<id>
    running: bool = True  # False when Docker lists the container as anything but running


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
    vnc_password: str = field(default="", repr=False)
    view_password: str = field(default="", repr=False)
    ended: bool = False  # set (lock-free to read) once the lease leaves the pool; the gateway closes its tunnels
    # Session gateway capabilities (gateway.py): one for CDP, one for noVNC, so
    # a view-only link never carries the key to the unauthenticated CDP.
    cdp_cap: str = field(default="", repr=False)
    vnc_cap: str = field(default="", repr=False)
    # Held while one desktop or phone action runs, so two actions never interleave on one box.
    actions: threading.Lock = field(default_factory=threading.Lock, repr=False, compare=False)


def volume_for(session_id):
    """Named Docker volume that holds the session's copied profile."""
    return VOLUME_PREFIX + session_id


def network_for(session_id):
    """User-defined Docker network that isolates one session (CDP has no authentication)."""
    return NETWORK_PREFIX + session_id


def bridge_for(network):
    """Linux bridge name for a pool network: ``obp-`` + 11 hex chars of its name's SHA-256."""
    return BRIDGE_PREFIX + hashlib.sha256(network.encode("utf-8")).hexdigest()[:11]


def new_vnc_passwords():
    """Two distinct random VNC passwords: (control, view-only)."""
    while True:
        control, view = ("".join(secrets.choice(VNC_PASSWORD_ALPHABET) for _ in range(VNC_PASSWORD_LENGTH))
                         for _ in range(2))
        if control != view:
            return control, view


def vnc_passfile(control, view):
    """x11vnc ``-passwdfile`` text: the control password, then the view-only one after the marker."""
    if (not all(isinstance(p, str) and VNC_PASSWORD_PATTERN.fullmatch(p) for p in (control, view))
            or control == view):
        raise ValueError("VNC passwords must be two distinct 8-character alphanumeric strings")
    return f"{control}\n{VIEW_ONLY_MARKER}\n{view}\n"


def require_advertise_host(host):
    """Return ``host`` when it is an IP literal or ``localhost``; refuse anything else loudly.

    Chromium's DevTools endpoint rejects requests whose Host header is a DNS
    name (DNS-rebinding protection), so a ``cdp_ws_url`` built on a hostname
    would never connect.
    """
    if host == "localhost":
        return host
    try:
        ipaddress.ip_address(host.strip("[]") if isinstance(host, str) else host)
    except ValueError:
        raise PoolError(500, "invalid_advertise_host",
                        f"advertise host must be an IP address or localhost, not {host!r}: "
                        "Chromium DevTools refuses connections addressed to a DNS name") from None
    return host


def _url_host(host):
    """``host`` ready for a URL authority: IPv6 literals are bracketed."""
    return f"[{host}]" if ":" in host and not host.startswith("[") else host


def session_document(lease, advertise_host, gateway_port=None):
    """The document POST /sessions (201) and POST /sessions/{id}/renew (200) return.

    Without ``gateway_port`` the links point straight at the published
    loopback ports, which only works on the pool host itself. With it they go
    through the session gateway on ``advertise_host:gateway_port`` under
    ``/b/<session>/<capability>/{cdp,vnc}/``; noVNC then needs ``path`` (no
    leading slash: noVNC 1.3.0 builds ``'/' + path``) to find websockify
    behind that prefix. The noVNC passwords sit in the URL fragment, which
    browsers never send to a server, so they stay out of access logs; noVNC
    reads ``password``, ``autoconnect``, ``path`` and ``view_only`` from the
    fragment first. ``view_only`` and ``path`` are explicit because noVNC
    stores settings per origin, and with a gateway every session shares one.
    """
    container = lease.container
    host = _url_host(require_advertise_host(advertise_host))
    if gateway_port is None:
        cdp = f"ws://{host}:{container.cdp_port}{container.cdp_path}"
        novnc = f"http://{host}:{container.vnc_port}/vnc.html#autoconnect=1"
    else:
        base = f"b/{lease.session_id}"
        cdp = f"ws://{host}:{gateway_port}/{base}/{lease.cdp_cap}/cdp{container.cdp_path}"
        vnc_prefix = f"{base}/{lease.vnc_cap}/vnc"
        novnc = f"http://{host}:{gateway_port}/{vnc_prefix}/vnc.html#autoconnect=1&path={vnc_prefix}/websockify"
    return {
        "cdp_ws_url": cdp,
        "vnc_url": f"{novnc}&view_only=0&password={lease.vnc_password}",
        "vnc_view_url": f"{novnc}&view_only=1&password={lease.view_password}",
        "expires_at": format_utc(lease.expires_at),
    }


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


def _same_container(a, b):
    """``docker ps`` prints short ids and ``docker run`` full ones: equal when one prefixes the other."""
    return bool(a) and bool(b) and (a.startswith(b) or b.startswith(a))


def _host_ports(ports):
    """Map ``{{.Ports}}`` text such as ``127.0.0.1:32768->9222/tcp`` to {container_port: host_port}."""
    return {int(container): int(host) for _, host, container in PORT_MAPPING.findall(ports)}


def parse_probe_output(output, targets):
    """``(leaks, egress_error)`` from PROBE_SCRIPT's output; no egress line counts as an egress failure."""
    leaks, egress_error = [], "probe printed no egress result"
    for line in output.splitlines():
        word, _, rest = line.strip().partition(" ")
        if word == "OPEN" and rest in targets:
            leaks.append(rest)
        elif word == "EGRESS":
            egress_error = None if rest == "ok" else rest
    return leaks, egress_error


class DockerRuntime:
    """Runs the ``docker`` command line; the pool's only I/O boundary.

    ``command`` is the argv prefix, so ``("docker", "--context", "colima")``
    targets the same daemon the operator sees. ``job`` is the value of the
    ``agentsworld.job`` label that marks containers as this pool's. Failures
    surface as ``RuntimeUnavailable``; stderr is never copied into exception
    text.
    """

    def __init__(self, command=("docker",), image=DEFAULT_IMAGE, job=DEFAULT_JOB, timeout=120.0,
                 ready_seconds=DEFAULT_READY_SECONDS, egress_fix_command=None, start_command=None,
                 stop_command=None):
        self.command = tuple(command)
        self.image = image
        self.job = job
        self.timeout = timeout
        self.ready_seconds = ready_seconds
        # argv run (not through docker) to (re)apply the VM egress firewall; None = cannot self-fix.
        self.egress_fix_command = tuple(egress_fix_command) if egress_fix_command else None
        # argv that starts the VM Docker runs in, e.g. after a host reboot; None = cannot self-start.
        self.start_command = tuple(start_command) if start_command else None
        # argv that stops that VM by force when starting it did not bring Docker back.
        self.stop_command = tuple(stop_command) if stop_command else None
        self._disk_cache = None  # (monotonic time, free GiB) of the last successful measurement

    def run(self, *args, check=True, input=None):
        """Run ``docker <args>`` (``input`` goes to stdin) and return the CompletedProcess with text output."""
        command = [*self.command, *args]
        try:
            result = subprocess.run(
                command,
                capture_output=True,
                encoding="utf-8",
                errors="replace",
                timeout=self.timeout,
                input=input,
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
        named volume populated by copy, never a bind mount. Each session runs
        on its own user-defined network from the pool's range (10.213.0.0/16,
        bridge ``obp-*``), never the default bridge. That alone does NOT
        isolate boxes under Colima/Lima: the VM's host gateway (192.168.5.2)
        is the pool host's loopback, where every box's published ports are
        forwarded, and egress reaches the tailnet. The VM firewall installed
        for ``obp-*`` bridges blocks those paths, and
        ``PoolService.check_isolation`` proves it before leasing. ``/tmp`` is a
        tmpfs, which the image's entrypoint requires for its profile and VNC
        secrets. The environment names where the VNC secrets will appear; the
        secrets themselves arrive over ``docker exec`` stdin after start.

        The profile volume is mounted read-only: the entrypoint copies it into
        its tmpfs profile and Chromium never uses it in place. Every box is
        headful on its own Xvfb display, whatever ``headful`` says, so the
        operator can always watch and take over; ``headful`` is only recorded
        on the lease. Headless saves little inside a box (Xvfb is virtual and
        steals no focus) and would leave the operator a blank screen.

        Hardening: no capabilities (the box runs as uid 1000 and binds only
        ports above 1024), no-new-privileges, a task limit, and a read-only
        root. Everything the box writes goes to tmpfs: ``/tmp`` (runtime dir,
        profile copy, X socket, VNC secrets, and Chromium's shared memory via
        --disable-dev-shm-usage) and ``/home/browser`` (fontconfig, openbox
        and NSS caches). The read-only root is unverified at runtime until the
        live smoke runs; if the image writes elsewhere the box fails to start
        and the launch fails cleanly.
        """
        return [
            "run", "--detach",
            "--name", NAME_PREFIX + session_id,
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            "--network", network_for(session_id),
            "--memory", MEMORY_LIMIT,
            "--cpus", CPU_LIMIT,
            "--pids-limit", PIDS_LIMIT,
            *HARDENING,
            "--read-only",
            "--tmpfs", "/tmp",
            "--tmpfs", HOME_TMPFS,
            "--publish", f"127.0.0.1::{CDP_PORT}",
            "--publish", f"127.0.0.1::{VNC_PORT}",
            "--env", f"{PROFILE_ENV}={PROFILE_TARGET}",
            "--env", f"{HEADLESS_ENV}=0",
            "--env", f"{VNC_SECRETS_ENV}={VNC_SECRETS_PATH}",
            "--mount", f"type=volume,source={volume_for(session_id)},target={PROFILE_TARGET},readonly",
            self.image,
        ]

    def _seed_args(self, session_id):
        """A throwaway, labelled, offline container that holds the volume for ``docker cp``.

        When started it only hands the copied files to the browser user:
        ``docker cp`` creates them owned by root, and Chromium profiles hold
        owner-only files the browser could not otherwise read.
        """
        return [
            "create",
            "--name", f"{NAME_PREFIX}seed-{session_id}",
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            "--network", "none",
            "--user", "0",
            # chown -R as root over files `docker cp` created as root: CHOWN to hand them over,
            # DAC_READ_SEARCH to walk directories whatever modes the seed copied in. Nothing else.
            "--cap-drop", "ALL", "--cap-add", "CHOWN", "--cap-add", "DAC_READ_SEARCH",
            "--security-opt", "no-new-privileges", "--read-only", "--pids-limit", "16",
            "--entrypoint", "chown",
            "--mount", f"type=volume,source={volume_for(session_id)},target={PROFILE_TARGET}",
            self.image,
            "-R", BROWSER_UID, PROFILE_TARGET,
        ]

    def _seed(self, session_id, seed_profile):
        """Copy the seed profile directory into the session volume; the host copy is never mounted."""
        helper = self.run(*self._seed_args(session_id)).stdout.strip()
        try:
            self.run("cp", f"{seed_profile}/.", f"{helper}:{PROFILE_TARGET}")
            self.run("start", "--attach", helper)
        finally:
            self.run("rm", "--force", helper, check=False)

    def _host_port(self, container_id, container_port):
        text = self.run("port", container_id, f"{container_port}/tcp").stdout
        for line in text.splitlines():
            host_port = line.rsplit(":", 1)[-1]
            if host_port.isdigit():
                return int(host_port)
        raise RuntimeUnavailable(f"no host port published for {container_port}/tcp")

    def _network_args(self, session_id, subnet_index):
        network = network_for(session_id)
        return [
            "network", "create",
            "--subnet", f"{NETWORK_SUBNET_PREFIX}.{subnet_index}.0/24",
            "--opt", f"com.docker.network.bridge.name={bridge_for(network)}",
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            network,
        ]

    def create_network(self, session_id):
        """Create the session's network on a free /24 of the pool range; returns its gateway (the VM side) IP."""
        for _ in range(NETWORK_CREATE_ATTEMPTS):
            index = secrets.randbelow(256)
            if self.run(*self._network_args(session_id, index), check=False).returncode == 0:
                return f"{NETWORK_SUBNET_PREFIX}.{index}.1"
        raise RuntimeUnavailable(f"network {network_for(session_id)} could not be created")

    def probe_isolation(self, probe_id, targets, egress=EGRESS_CHECK_TARGET):
        """Probe from a throwaway box on a fresh pool network; returns ``(leaks, egress_error)``.

        ``leaks``: the targets (``host:port``) the box can open a TCP
        connection to, plus ``<network gateway>:22`` (the VM's sshd, which the
        VM's INPUT rules must hide) when reachable. ``egress_error``: None when
        the box resolved ``egress`` and connected to it, else the reason. So
        neither an open box nor a box with no internet passes.

        Runs the pool image (``--pull never``) with no privileges on a network
        made exactly like a session's, so the VM firewall applies to it as it
        does to boxes. The network is removed whatever happens.
        """
        gateway = self.create_network(probe_id)
        targets = [*targets, f"{gateway}:22"]
        try:
            output = self.run(
                "run", "--rm", "--pull", "never",
                "--network", network_for(probe_id),
                "--label", f"{JOB_LABEL}={self.job}",
                *HARDENING, "--read-only", "--pids-limit", "16", "--memory", "128m",
                "--entrypoint", "python3",
                self.image, "-c", PROBE_SCRIPT, egress, *targets,
            ).stdout
        finally:
            self.run("network", "rm", network_for(probe_id), check=False)
        return parse_probe_output(output, targets)

    def ensure_egress_rules(self):
        """Run the configured egress-firewall command; True when it exited 0, False when none is set or it failed."""
        if self.egress_fix_command is None:
            return False
        try:
            result = subprocess.run(self.egress_fix_command, capture_output=True, timeout=EGRESS_FIX_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired):
            return False
        return result.returncode == 0

    def answers(self):
        """True when Docker lists this pool's containers."""
        try:
            self.list_containers()
        except PoolError:
            return False
        return True

    def start_engine(self):
        """Start the VM Docker runs in; True once Docker answers, None when no start command is set.

        A start command can exit 0 while Docker stays down (Colima does nothing
        when the VM is already running). The VM is then forced to stop and
        started once more, at most once per FORCE_STOP_SECONDS, because that
        ends every box, and never when the docker program itself is missing. No
        command is begun while the installer holds a fresh lock. No start is
        begun while an earlier one is still running, nor without COLIMA_HOME:
        Colima ignores a missing one and would create the VM beside the
        operator's own.
        """
        if self.start_command is None:
            return None
        home = os.environ.get("COLIMA_HOME")
        if home and not os.path.isdir(home):
            _log("not starting the runtime: COLIMA_HOME does not exist; run the installer again")
            return False
        if _install_running():
            _log("not starting the runtime: the installer is running")
            return False
        if _command_running(self.start_command):
            _log("not starting the runtime: an earlier start is still running")
            return False
        self._run_engine_command(self.start_command)
        if self._answers_soon():
            return True
        if self.stop_command is None or _fresh(FORCE_STOP_STAMP, FORCE_STOP_SECONDS):
            return False
        if shutil.which(self.command[0]) is None:
            _log(f"not forcing the runtime to stop: {self.command[0]} is not installed")
            return False
        if _install_running():
            return False
        try:
            FORCE_STOP_STAMP.touch()
        except OSError as exc:
            _log(f"not forcing the runtime to stop: cannot record it ({type(exc).__name__})")
            return False
        _log("the runtime still does not answer; forcing it to stop and starting it again")
        self._run_engine_command(self.stop_command)
        if _install_running():
            return False  # the installer starts the VM itself
        self._run_engine_command(self.start_command)
        return self._answers_soon()

    def _answers_soon(self):
        """True once Docker answers, asking again for ANSWER_WAIT_SECONDS: it may still be coming up."""
        deadline = time.monotonic() + ANSWER_WAIT_SECONDS
        while not self.answers():
            if time.monotonic() >= deadline:
                return False
            time.sleep(2)
        return True

    @staticmethod
    def _run_engine_command(command):
        """Run a VM start or stop command to its end, in its own session: the VM must outlive this service."""
        try:
            code = subprocess.run(command, stdin=subprocess.DEVNULL, start_new_session=True,
                                  timeout=RUNTIME_START_TIMEOUT_SECONDS).returncode
        except (OSError, subprocess.TimeoutExpired) as exc:
            _log(f"{command[0]} did not run to the end: {type(exc).__name__}")
        else:
            if code != 0:
                _log(f"{command[0]} exited {code}")

    def _deliver_vnc_secrets(self, container_id, vnc_passwords):
        """Write the x11vnc password file into the container's tmpfs over stdin, atomically.

        Nothing secret is in argv, the environment or ``docker inspect``; the
        entrypoint waits for the file and x11vnc deletes it once read.
        """
        self.run(
            "exec", "--interactive", container_id,
            "sh", "-c", 'umask 077 && cat > "$1.part" && mv "$1.part" "$1"', "sh", VNC_SECRETS_PATH,
            input=vnc_passfile(*vnc_passwords),
        )

    def exec_args(self, container_id, argv, timeout_seconds):
        """Exact ``docker`` arguments that run ``argv`` inside a box, bounded by coreutils ``timeout``."""
        return ["exec", container_id, "timeout", "--kill-after=2", str(max(1, int(timeout_seconds))), *argv]

    def exec_box(self, container_id, argv, timeout_seconds, max_output_bytes):
        """Run ``argv`` inside a running box and return its stdout as bytes.

        ``argv`` is passed to ``docker exec`` as a list: no shell parses it.
        Bounded twice: ``timeout`` inside the box kills the command, and a
        host-side timer kills ``docker exec`` a little later in case the
        engine itself hangs. stdout is read up to the cap plus one byte;
        anything larger is killed and refused, never buffered whole. stderr
        is discarded, so no box text reaches an error message.
        """
        command = [*self.command, *self.exec_args(container_id, argv, timeout_seconds)]
        try:
            proc = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.DEVNULL)
        except (OSError, ValueError) as exc:
            raise RuntimeUnavailable("docker exec could not run") from exc
        timed_out = threading.Event()

        def expire():
            timed_out.set()
            proc.kill()

        timer = threading.Timer(timeout_seconds + EXEC_HOST_GRACE_SECONDS, expire)
        timer.start()
        try:
            data = proc.stdout.read(max_output_bytes + 1)
            if len(data) > max_output_bytes:
                proc.kill()
                raise PoolError(502, "output_too_large", f"action output exceeded {max_output_bytes} bytes")
            returncode = proc.wait()
        finally:
            timer.cancel()
            proc.stdout.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait()
        # coreutils timeout exits 124 (TERM) or 137 (KILL) when the in-box limit fires.
        if timed_out.is_set() or returncode in (124, 137):
            raise PoolError(504, "action_timeout", "the action timed out")
        if returncode != 0:
            raise PoolError(502, "action_failed", f"the action exited {returncode}")
        return data

    def _get_json(self, url):
        """GET ``url`` without any environment proxy and decode the JSON body."""
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(url, timeout=2) as response:
            return json.loads(response.read(1 << 16))

    def _cdp_path(self, cdp_port):
        """Wait (bounded) until Chromium answers ``/json/version``; return its browser target path."""
        deadline = time.monotonic() + self.ready_seconds
        while True:
            try:
                ws_url = self._get_json(f"http://127.0.0.1:{cdp_port}/json/version")["webSocketDebuggerUrl"]
                path = urlsplit(ws_url).path
                if path.startswith("/devtools/browser/"):
                    return path
            except (OSError, ValueError, KeyError, TypeError, AttributeError):
                pass
            if time.monotonic() >= deadline:
                raise RuntimeUnavailable("browser never became ready")
            time.sleep(0.5)

    def create(self, session_id, headful, seed_profile=None, vnc_passwords=None):
        """Create the session volume and network, copy the seed profile in, start the browser.

        ``vnc_passwords`` is the (control, view-only) pair handed to x11vnc.
        Returns once CDP answers. Any failure after the volume exists tears
        the session down before it propagates, so a failed launch leaves no
        container, volume or network.
        """
        if vnc_passwords is None:
            raise ValueError("create needs the session's VNC passwords")
        volume = volume_for(session_id)
        if self._volume_exists(volume):  # a leftover would hand this launch an earlier profile
            self.run("volume", "rm", volume, check=False)
            if self._volume_exists(volume):
                raise RuntimeUnavailable(f"volume {volume} is left over from an earlier session and cannot be removed")
        self.run(*self._volume_args(session_id))
        container_id = None
        try:
            self.create_network(session_id)
            if seed_profile is not None:
                self._seed(session_id, seed_profile)
            container_id = self.run(*self.run_args(session_id, headful)).stdout.strip() or None
            if container_id is None:
                raise RuntimeUnavailable("docker run returned no container id")
            self._deliver_vnc_secrets(container_id, vnc_passwords)
            cdp_port = self._host_port(container_id, CDP_PORT)
            vnc_port = self._host_port(container_id, VNC_PORT)
            return Container(session_id, container_id, cdp_port, vnc_port, self._cdp_path(cdp_port))
        except Exception:
            self.discard(session_id, container_id)
            raise

    def _volume_args(self, session_id):
        return [
            "volume", "create",
            "--label", f"{JOB_LABEL}={self.job}",
            "--label", f"{SESSION_LABEL}={session_id}",
            volume_for(session_id),
        ]

    def discard(self, session_id, container_id=None):
        """Best-effort teardown after a failed launch; never raises.

        Removes the container this launch created by id. Only when ``docker
        run`` itself failed (no id) does it fall back to the session's
        container name; PoolService never runs two launches or a launch and a
        removal for one session at once, so that name is this launch's.
        """
        try:
            self.run("rm", "--force", container_id or NAME_PREFIX + session_id, check=False)
            self.run("volume", "rm", volume_for(session_id), check=False)
            self.run("network", "rm", network_for(session_id), check=False)
        except PoolError:
            pass

    def _volume_exists(self, volume):
        text = self.run("volume", "ls", "--filter", f"name={volume}", "--format", "{{.Name}}").stdout
        return volume in text.split()

    def _network_exists(self, network):
        text = self.run("network", "ls", "--filter", f"name={network}", "--format", "{{.Name}}").stdout
        return network in text.split()

    def remove(self, container):
        """Remove the container, its volume and network; succeed only once both are confirmed gone."""
        self.run("rm", "--force", container.container_id, check=False)
        volume = volume_for(container.session_id)
        self.run("volume", "rm", volume, check=False)
        self.remove_network(container.session_id)
        if self._volume_exists(volume):
            raise RuntimeUnavailable(f"volume {volume} still present after removal")

    def remove_volume(self, session_id):
        """Remove the session's profile volume; succeed only once it is confirmed gone."""
        volume = volume_for(session_id)
        self.run("volume", "rm", volume, check=False)
        if self._volume_exists(volume):
            raise RuntimeUnavailable(f"volume {volume} still present after removal")

    def remove_network(self, session_id):
        """Remove the session's network; succeed only once it is confirmed gone."""
        network = network_for(session_id)
        self.run("network", "rm", network, check=False)
        if self._network_exists(network):
            raise RuntimeUnavailable(f"network {network} still present after removal")

    def _list_labelled(self, kind, name_for):
        text = self.run(
            kind, "ls",
            "--filter", f"label={SESSION_LABEL}",
            "--filter", f"label={JOB_LABEL}={self.job}",
            "--format", NETWORK_LIST_FORMAT,
        ).stdout
        sessions = []
        for line in text.splitlines():
            name, _, session_id = line.partition("\t")
            if session_id and name == name_for(session_id):
                sessions.append(session_id)
        return sessions

    def list_networks(self):
        """Session ids of every network carrying this pool's job and session labels."""
        return self._list_labelled("network", network_for)

    def list_volumes(self):
        """Session ids of every profile volume carrying this pool's job and session labels."""
        return self._list_labelled("volume", volume_for)

    def list_containers(self):
        """Every container carrying this pool's job and session labels, with its state and host ports."""
        text = self.run(
            "ps", "--all",
            "--filter", f"label={SESSION_LABEL}",
            "--filter", f"label={JOB_LABEL}={self.job}",
            "--format", LIST_FORMAT,
        ).stdout
        records = []
        for line in text.splitlines():
            fields = line.split("\t")
            if len(fields) != 4:
                continue
            container_id, session_id, state, ports = fields
            host = _host_ports(ports)
            records.append(Container(session_id, container_id, host.get(CDP_PORT, 0), host.get(VNC_PORT, 0),
                                     running=state == "running"))
        return records

    def disk_free_args(self):
        """A throwaway, offline container of the pool image that runs ``df`` on its own root.

        A container's root is an overlay whose writable layer lives under the
        engine's data root, and overlayfs reports the upper layer's filesystem
        for statfs, so this measures the disk containers actually fill: the
        VM's disk under Colima, OrbStack or Docker Desktop, not the host's.
        ``--pull never``: a refusal check never downloads anything.
        """
        return [
            "run", "--rm", "--pull", "never", "--network", "none",
            "--label", f"{JOB_LABEL}={self.job}",
            *HARDENING, "--pids-limit", "16",
            "--entrypoint", "df",
            self.image,
            "-Pk", "/",
        ]

    def disk_free_gb(self):
        """Free space in GiB on the disk backing the engine's containers, cached for DISK_CACHE_SECONDS.

        Failures are never cached; an unparseable answer refuses closed.
        """
        now = time.monotonic()
        if self._disk_cache is not None and now - self._disk_cache[0] < DISK_CACHE_SECONDS:
            return self._disk_cache[1]
        lines = self.run(*self.disk_free_args()).stdout.strip().splitlines()
        try:
            available_kib = int(lines[-1].split()[3])
        except (IndexError, ValueError):
            raise RuntimeUnavailable("free disk space could not be measured") from None
        free_gb = available_kib * 1024 / BYTES_PER_GB
        self._disk_cache = (now, free_gb)
        return free_gb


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
        self._busy = set()  # sessions with a launch or removal in flight that no live lease owns
        self._isolation_targets = None  # None: no isolation check configured (unit tests, standalone use)
        self._isolation = None  # {"ok": bool, "detail": str} once configured
        self._isolation_checked = None  # monotonic time of the last probe
        self._runtime_failures = 0  # sweeps in a row the runtime did not answer (sweeper thread only)
        self._draining = False
        self.gateway_port = None  # set by gateway.start_gateway; documents then route through it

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
        if candidate == self._seed_root or not candidate.is_relative_to(self._seed_root):
            raise PoolError(403, "seed_outside_root", "seed profile must be a directory inside the seed root")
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

    def session_document(self, lease, advertise_host):
        """``session_document`` for ``lease``, through the session gateway when one is running."""
        return session_document(lease, advertise_host, self.gateway_port)

    def list_sessions(self, advertise_host):
        """The GET /sessions document: every launched lease, oldest first, with its noVNC links.

        In-flight reservations are left out; they have no container to watch yet.
        """
        with self._lock:
            leases = sorted((l for l in self._leases.values() if l.container is not None),
                            key=lambda l: (l.created_at, l.session_id))
            sessions = []
            for lease in leases:
                document = self.session_document(lease, advertise_host)
                sessions.append({
                    "session_id": lease.session_id,
                    "vnc_url": document["vnc_url"],
                    "vnc_view_url": document["vnc_view_url"],
                    "expires_at": document["expires_at"],
                    "headful": lease.headful,
                })
            return {"sessions": sessions}

    def now(self):
        """The pool clock in epoch seconds. Lock-free, for the gateway's per-tick expiry check."""
        return self._clock()

    def acquire(self, session_id, seed_profile=None, headful=False):
        """Lease a browser for ``session_id``: reserved first, then launched.

        Reservations count against ``max_sessions`` and the disk floor is
        checked before anything is created. Docker is never called with the
        lock held. The reservation is filled or dropped only if it is still
        the same object, and the session stays busy (409 ``session_busy`` to a
        new acquire) until its launch, or the removal of a container launched
        for a reservation released mid-launch, has finished. Each lease gets a
        fresh control and view-only VNC password.
        """
        require_session_id(session_id)
        seed = self.resolve_seed(seed_profile) if seed_profile is not None else None
        self._expire_quietly()
        free_gb = self._disk_free_gb()  # may run a container: outside the lock
        with self._lock:
            if self._draining:
                raise PoolError(503, "draining", "pool is draining")
            if self._isolation is not None and not self._isolation["ok"]:
                raise PoolError(503, self._isolation["code"], self._isolation["detail"])
            if session_id in self._leases:
                raise PoolError(409, "session_exists", "session already holds a lease")
            if session_id in self._busy:
                raise PoolError(409, "session_busy", "an earlier launch or removal for this session is still running")
            if len(self._leases) >= self.max_sessions:
                raise PoolError(429, "capacity_reached", f"pool already holds {self.max_sessions} sessions")
            if free_gb < self.min_free_gb:
                raise PoolError(507, "low_disk", f"{free_gb:.1f} GB free is below the {self.min_free_gb} GB floor")
            reservation = Lease(session_id, 0.0, 0.0, None, bool(headful))
            self._leases[session_id] = reservation
            self._busy.add(session_id)
        vnc_passwords = new_vnc_passwords()
        try:
            container = self._runtime.create(session_id, bool(headful), seed, vnc_passwords=vnc_passwords)
        except Exception as exc:
            with self._lock:
                if self._leases.get(session_id) is reservation:
                    del self._leases[session_id]
                reservation.ended = True
                self._busy.discard(session_id)
            if isinstance(exc, PoolError):
                raise
            raise RuntimeUnavailable("browser launch failed") from exc
        unproven = None
        with self._lock:
            if self._isolation is not None and not self._isolation["ok"]:
                # Isolation was lost during the launch: this box must not be handed out.
                unproven = PoolError(503, self._isolation["code"], self._isolation["detail"])
                if self._leases.get(session_id) is reservation:
                    del self._leases[session_id]
                reservation.ended = True
            elif self._leases.get(session_id) is reservation and not reservation.ended:
                reservation.container = container
                reservation.vnc_password, reservation.view_password = vnc_passwords
                reservation.cdp_cap, reservation.vnc_cap = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
                reservation.created_at = self._clock()
                reservation.expires_at = reservation.created_at + self.ttl_seconds
                self._busy.discard(session_id)
                return reservation
        try:
            self._remove(container)  # not handed out: the session stays busy until this is gone
        finally:
            with self._lock:
                self._busy.discard(session_id)
        raise unproven or PoolError(503, "launch_aborted", "session was released during launch")

    def renew(self, session_id):
        """Extend the session's lease by the TTL from now; 404 once it has lapsed."""
        self._expire_quietly()
        with self._lock:
            lease = self._leases.get(session_id)
            if lease is None or lease.container is None:
                raise PoolError(404, "not_found", "no live lease for session")
            lease.expires_at = self._clock() + self.ttl_seconds
            return lease

    def release(self, session_id):
        """End the session's lease and remove its container; 404 when it holds none.

        Releasing an in-flight reservation leaves the container to the launch,
        which removes it when it finishes.
        """
        with self._lock:
            lease = self._leases.pop(session_id, None)
            if lease is None:
                raise PoolError(404, "not_found", "no lease for session")
            lease.ended = True
            if lease.container is None:
                return lease
            self._busy.add(session_id)
        self._teardown([lease])
        return lease

    def expire_idle(self):
        """Remove every lease whose container outlived its TTL; returns how many expired.

        The lease is dropped even when removal fails, so what is left shows up
        as an orphan and the next ``reconcile`` retries it.
        """
        with self._lock:
            expired = self._expire_locked()
        self._teardown(expired)
        return len(expired)

    def reconcile(self):
        """Converge Docker and the leases; returns how many containers were removed.

        Removes pool containers no lease owns, ends leases whose container
        exited or vanished (removing its container, volume and network and
        freeing the slot), then removes pool networks and volumes no lease
        owns. Docker is listed and called outside the lock; a lease is judged
        only if it was already launched before the listing and is still the
        same object, and sessions with a launch or removal in flight are left
        alone. Every removal is attempted before the first failure is raised,
        so one stuck container never shields the rest.
        """
        with self._lock:
            judged = {sid: lease for sid, lease in self._leases.items() if lease.container is not None}
        listed = self._runtime.list_containers()
        with self._lock:
            orphans = [c for c in listed if c.session_id not in self._leases and c.session_id not in self._busy]
            ended = []
            for sid, lease in judged.items():
                if self._leases.get(sid) is not lease:
                    continue
                match = next((c for c in listed if _same_container(c.container_id, lease.container.container_id)), None)
                if match is None or not match.running:
                    del self._leases[sid]
                    lease.ended = True
                    ended.append(lease)
            doomed = orphans + [lease.container for lease in ended]
            if ended and self._isolation_targets is not None:
                self._isolation_checked = None  # boxes died under leases (a VM restart?): re-prove isolation now
            sessions = {c.session_id for c in doomed}
            self._busy.update(sessions)
        failure = None
        try:
            self._remove_all(doomed)
        except PoolError as exc:
            failure = exc
        finally:
            with self._lock:
                self._busy.difference_update(sessions)
        try:
            self._remove_orphan_networks_and_volumes()
        except PoolError as exc:
            failure = failure or exc
        if failure is not None:
            raise failure
        return len(doomed)

    def drain(self):
        """Refuse new leases, release every lease and remove every pool container."""
        with self._lock:
            self._draining = True
            leases = list(self._leases.values())
            self._leases.clear()
            launched = [lease for lease in leases if lease.container is not None]
            for lease in leases:
                lease.ended = True
            self._busy.update(lease.session_id for lease in launched)
        try:
            self._teardown(launched)
        except PoolError:
            pass  # what failed is an orphan now: reconcile below retries it and raises if it stays
        return len(leases) + self.reconcile()

    # Actions ----------------------------------------------------------------

    def action_lease(self, session_id):
        """The session's launched, unexpired lease, for running an action in its box.

        Refuses exactly like ``acquire`` while the pool is draining or the
        isolation check is failing: a box that may reach the pool host is not
        driven any further.
        """
        require_session_id(session_id)
        with self._lock:
            self._require_serving_locked()
            lease = self._leases.get(session_id)
            if lease is None or lease.container is None or lease.expires_at <= self._clock():
                raise PoolError(404, "not_found", "no live lease for session")
            return lease

    def _require_serving_locked(self):
        if self._draining:
            raise PoolError(503, "draining", "pool is draining")
        if self._isolation is not None and not self._isolation["ok"]:
            raise PoolError(503, self._isolation["code"], self._isolation["detail"])

    def require_action_allowed(self, lease):
        """Called holding ``lease.actions``, right before an action touches the box.

        The wait for the box can be long (one action at a time), so the checks
        ``action_lease`` made are made again: the lease may have ended, the
        pool may be draining, or the isolation check may have failed meanwhile.
        """
        with self._lock:
            self._require_serving_locked()
        if lease.ended:
            raise PoolError(404, "not_found", "the lease ended while the action waited")

    def desktop_action(self, session_id, action, params=None):
        """Run one allow-listed desktop action in the session's box (see ``desktop_actions``).

        Returns None, a small JSON-ready value, or PNG bytes for a
        screenshot. One action runs at a time per box.
        """
        _alias_module()
        import desktop_actions

        lease = self.action_lease(session_id)
        container_id = lease.container.container_id

        def execute(argv, timeout_seconds, max_output_bytes):
            if lease.ended:
                raise PoolError(404, "not_found", "the lease ended while the action ran")
            try:
                return self._runtime.exec_box(container_id, argv, timeout_seconds, max_output_bytes)
            except PoolError:
                raise
            except Exception as exc:
                raise RuntimeUnavailable("the action could not run") from exc

        desktop_actions.build_plan(action, params)  # refuse a bad request before waiting for the box
        with lease.actions:
            self.require_action_allowed(lease)
            return desktop_actions.perform(execute, action, params)

    # Isolation (B1) -----------------------------------------------------------

    def configure_isolation(self, targets):
        """Refuse leases until a probe proves no box can reach any of ``targets`` (``host:port``)."""
        with self._lock:
            self._isolation_targets = tuple(targets)
            self._isolation = {"ok": False, "code": "isolation_failed", "detail": "isolation not checked yet"}
            self._isolation_checked = None

    def check_isolation(self):
        """Probe isolation and egress; on a failure re-apply the egress rules and probe again; record the result.

        Boxes must not reach the pool host (else 503 ``isolation_failed``) and
        must reach the internet (else 503 ``egress_broken``: a firewall that
        drops everything would otherwise read as isolated). Self-resolves
        first and fails closed after: while the result is not ok, ``acquire``
        refuses with that code. A probe that cannot run counts as
        ``isolation_failed``. Returns None when no check is configured.
        """
        targets = self._isolation_targets
        if targets is None:
            return None
        probe_id = f"probe-{secrets.token_hex(4)}"
        with self._lock:
            self._busy.add(probe_id)  # reconcile must not remove the probe's network mid-probe
        try:
            leaks, egress_error = self._runtime.probe_isolation(probe_id, targets)
            fixed = False
            if leaks or egress_error:
                fixed = self._runtime.ensure_egress_rules()
                if fixed:
                    leaks, egress_error = self._runtime.probe_isolation(probe_id, targets)
            why = "after re-applying the egress rules" if fixed else "and the egress fix is not configured or failed"
            if leaks:
                result = {"ok": False, "code": "isolation_failed", "detail": f"boxes can reach {', '.join(leaks)} {why}"}
            elif egress_error:
                result = {"ok": False, "code": "egress_broken",
                          "detail": f"boxes cannot reach the internet ({egress_error}) {why}"}
            else:
                result = {"ok": True, "code": "ok", "detail": "egress rules re-applied; isolated" if fixed else "isolated"}
        except PoolError as exc:
            result = {"ok": False, "code": "isolation_failed", "detail": f"isolation probe could not run: {exc.message}"}
        except Exception as exc:  # noqa: BLE001 - fail closed on anything
            result = {"ok": False, "code": "isolation_failed",
                      "detail": f"isolation probe could not run: {type(exc).__name__}"}
        finally:
            with self._lock:
                self._busy.discard(probe_id)
        with self._lock:
            self._isolation = result
            self._isolation_checked = time.monotonic()
        return result

    def check_isolation_if_due(self):
        """Run ``check_isolation`` when it never ran, last failed, or is ISOLATION_CHECK_SECONDS old."""
        with self._lock:
            due = self._isolation_targets is not None and (
                self._isolation_checked is None or not self._isolation["ok"]
                or time.monotonic() - self._isolation_checked >= ISOLATION_CHECK_SECONDS)
        return self.check_isolation() if due else None

    def recover_runtime(self):
        """Start the runtime once it has failed to answer RUNTIME_FAILURES_BEFORE_START sweeps in a row.

        True when it answers again. After any failure leases wait for a fresh
        isolation proof: whoever brings the VM back, its firewall is rebuilt.
        """
        try:
            self._runtime.list_containers()
        except PoolError:
            self._runtime_failures += 1
        else:
            self._runtime_failures = 0
            return False
        with self._lock:
            if self._isolation_targets is not None:
                self._isolation = {"ok": False, "code": "isolation_failed", "detail": "the runtime did not answer"}
                self._isolation_checked = None
            if self._draining or self._runtime_failures < RUNTIME_FAILURES_BEFORE_START:
                return False
        self._runtime_failures = 0
        started = self._runtime.start_engine()
        if started is not None:
            _log("runtime was down: " + ("it answers again" if started else "it still does not answer, will try again"))
        return bool(started)

    def health(self):
        """Capacity and runtime summary; never raises."""
        with self._lock:
            draining, sessions, isolation = self._draining, len(self._leases), self._isolation
        try:
            free_gb = float(self._disk_free_gb())
        except PoolError:
            free_gb = None
        if draining:
            status = "draining"
        elif isolation is not None and not isolation["ok"]:
            status = isolation["code"]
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
            "isolation": None if isolation is None else isolation["code"],
            "isolation_detail": None if isolation is None else isolation["detail"],
        }

    # Internals --------------------------------------------------------------

    def _expire_locked(self):
        """Drop leases whose container outlived its TTL, mark them busy and return them. Caller holds the lock."""
        now = self._clock()
        expired = [lease for lease in self._leases.values() if lease.container is not None and lease.expires_at <= now]
        for lease in expired:
            del self._leases[lease.session_id]
            lease.ended = True
            self._busy.add(lease.session_id)
        return expired

    def _expire_quietly(self):
        """Expire idle leases on the caller's path without failing it for someone else's stuck box.

        A failed removal leaves an orphan that the sweep's ``reconcile`` retries.
        """
        try:
            self.expire_idle()
        except PoolError:
            pass

    def _teardown(self, leases):
        """Remove the leases' containers outside the lock; their sessions stay busy until done."""
        try:
            self._remove_all([lease.container for lease in leases])
        finally:
            with self._lock:
                self._busy.difference_update(lease.session_id for lease in leases)

    def _remove_orphan_networks_and_volumes(self):
        """Remove pool networks and volumes whose session holds no lease and has nothing in flight.

        Listed outside the lock, checked under it, removed outside it again.
        """
        listed = [(sid, self._runtime.remove_network) for sid in self._runtime.list_networks()]
        listed += [(sid, self._runtime.remove_volume) for sid in self._runtime.list_volumes()]
        with self._lock:
            doomed = [(sid, remove) for sid, remove in listed if sid not in self._leases and sid not in self._busy]
            sessions = {sid for sid, _ in doomed}
            self._busy.update(sessions)
        failure = None
        try:
            for sid, remove in doomed:
                try:
                    remove(sid)
                except PoolError as exc:
                    failure = failure or exc
                except Exception:
                    failure = failure or RuntimeUnavailable("network or volume removal failed")
        finally:
            with self._lock:
                self._busy.difference_update(sessions)
        if failure is not None:
            raise failure

    def _remove_all(self, containers):
        """Remove each container, attempting all of them; raise the first failure afterwards."""
        failure = None
        for container in containers:
            try:
                self._remove(container)
            except PoolError as exc:
                failure = failure or exc
        if failure is not None:
            raise failure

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


class CappedConnections:
    """Mix-in for a threading socketserver: at most ``max_connections`` handler threads at once.

    A connection past the cap is answered by ``reject_busy`` (a 503) and
    closed without a thread, so a flood cannot exhaust threads or memory.
    """

    max_connections = 64

    def process_request(self, request, client_address):
        if not self._slots().acquire(blocking=False):
            try:
                request.settimeout(1.0)
                self.reject_busy(request)
            except OSError:
                pass
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._slots().release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._slots().release()

    def _slots(self):
        slots = self.__dict__.get("_connection_slots")
        if slots is None:
            slots = self.__dict__["_connection_slots"] = threading.BoundedSemaphore(self.max_connections)
        return slots

    def reject_busy(self, sock):
        sock.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")


class MethodNotAllowed(PoolError):
    """405 for a known path; ``allowed`` becomes the Allow header."""

    def __init__(self, allowed):
        super().__init__(405, "method_not_allowed", f"use {allowed}")
        self.allowed = allowed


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

    def handle_one_request(self):
        """Serve one request; receiving it (wait, head and body) must finish within ``request_read_seconds``.

        ``timeout`` bounds each recv; this bounds the total, so a client that
        trickles bytes cannot hold a thread. When the deadline passes the
        socket is shut and the connection ends without a reply.
        """
        self._read_state = threading.Lock()
        self._read_done = self._read_aborted = False
        self._read_deadline = threading.Timer(getattr(self.server, "request_read_seconds", REQUEST_READ_SECONDS),
                                              self._abort_read)
        self._read_deadline.daemon = True
        self._read_deadline.start()
        try:
            super().handle_one_request()
        except OSError:
            self.close_connection = True  # the peer vanished or the deadline shut the socket: no traceback
        finally:
            self._read_deadline.cancel()

    def _abort_read(self):
        with self._read_state:
            if self._read_done:
                return
            self._read_aborted = True
        self.close_connection = True
        try:
            self.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

    def _request_received(self):
        """Stop the read deadline; False when it already fired (the socket is shut: do not act on the request)."""
        self._read_deadline.cancel()
        with self._read_state:
            self._read_done = True
            return not self._read_aborted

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

    def send_png(self, payload):
        """Write one PNG response."""
        self.send_response(200)
        self.send_header("Content-Type", "image/png")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(payload)

    def send_action_result(self, result):
        """An action's answer: PNG bytes as ``image/png``, anything else as ``{"result": ...}``."""
        if isinstance(result, (bytes, bytearray)):
            self.send_png(bytes(result))
        else:
            self.send_json(200, {"result": result})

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
        """Authorize, bound and drain the body, then dispatch on path and method.

        An unauthorized request is answered 401 before any body is read; when
        it carries a body the connection is closed, since that body is unread.
        """
        service = self.server.service
        try:
            service.authorize(self.headers.get("Authorization"))
        except PoolError as exc:
            if not self._request_received():
                return
            bodyless = not self.headers.get("Transfer-Encoding") and (self.headers.get("Content-Length") or "0").strip() == "0"
            try:
                self.send_error_json(exc.status, exc.code, exc.message, close=not bodyless,
                                     headers=[("WWW-Authenticate", "Bearer")] if exc.status == 401 else [])
            except OSError:  # the client already hung up (it may not wait for a 401 mid-body)
                self.close_connection = True
            return
        body = self.read_body()
        # The request is in; handling it may take longer (a launch waits for CDP). If the deadline fired first
        # the reply cannot be delivered, so do not launch a box nobody will hear about.
        if not self._request_received() or body is None:
            return
        try:
            url = urlsplit(self.path)
            parts = url.path.split("/")[1:]
            phones = self.server.phone_service
            if parts == ["health"]:
                self.allow(method, "GET")
                self.send_json(200, {**service.health(), "phone": None if phones is None else phones.summary()})
            elif parts == ["sessions"]:
                if method == "GET":
                    sessions = [{"kind": "desktop", **item}
                                for item in service.list_sessions(self.server.advertise_host)["sessions"]]
                    if phones is not None:
                        sessions += phones.list_sessions(self.server.advertise_host)["sessions"]
                    self.send_json(200, {"sessions": sessions})
                elif method == "POST":
                    self.create_session(body)
                else:
                    raise MethodNotAllowed("GET, POST")
            elif len(parts) == 2 and parts[0] == "sessions":
                self.allow(method, "DELETE")
                self.service_for(self.query_kind(url)).release(require_session_id(parts[1]))
                self.send_json(200, {"session_id": parts[1], "status": "released"})
            elif len(parts) == 3 and parts[0] == "sessions" and parts[2] == "renew":
                self.allow(method, "POST")
                chosen = self.service_for(self.query_kind(url))
                lease = chosen.renew(require_session_id(parts[1]))
                self.send_json(200, chosen.session_document(lease, self.server.advertise_host))
            elif len(parts) == 3 and parts[0] == "sessions" and parts[2] == "phone":
                self.allow(method, "POST")
                action, params = self.action_request(body)
                self.send_action_result(
                    self.service_for("phone").phone_action(require_session_id(parts[1]), action, params))
            elif len(parts) == 3 and parts[0] == "sessions" and parts[2] == "desktop":
                self.allow(method, "POST")
                action, params = self.action_request(body)
                self.send_action_result(service.desktop_action(require_session_id(parts[1]), action, params))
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

    @staticmethod
    def json_object(body):
        try:
            request = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, ValueError, RecursionError) as exc:
            raise PoolError(400, "invalid_json", "body must be a JSON object") from exc
        if not isinstance(request, dict):
            raise PoolError(400, "invalid_json", "body must be a JSON object")
        return request

    def action_request(self, body):
        """Split an action body ``{"action": name, ...parameters}`` into (name, parameters)."""
        request = self.json_object(body)
        return request.pop("action", None), request

    def service_for(self, kind):
        """The lease service for ``kind``: desktops (the default) or phones."""
        if kind is None or kind == "desktop":
            return self.server.service
        if kind == "phone":
            if self.server.phone_service is None:
                raise PoolError(503, "phone_unavailable", "this pool has no phone runtime configured")
            return self.server.phone_service
        raise PoolError(400, "invalid_kind", 'kind must be "desktop" or "phone"')

    @staticmethod
    def query_kind(url):
        """The ``kind`` query parameter (None when absent); more than one value is refused."""
        kinds = parse_qs(url.query, keep_blank_values=True).get("kind", [])
        if len(kinds) > 1:
            raise PoolError(400, "invalid_kind", "kind may be given once")
        return kinds[0] if kinds else None

    def create_session(self, body):
        request = self.json_object(body)
        service = self.service_for(request.get("kind"))
        session_id = require_session_id(request.get("session_id"))
        headful = request.get("headful", False)
        if not isinstance(headful, bool):
            raise PoolError(400, "invalid_headful", "headful must be a boolean")
        lease = service.acquire(session_id, request.get("seed_profile"), headful)
        self.send_json(201, service.session_document(lease, self.server.advertise_host))


class PoolHTTPServer(CappedConnections, ThreadingHTTPServer):
    """Binds ``address`` to ``service``; URLs in lease replies name ``advertise_host``.

    ``advertise_host`` must be an IP address or ``localhost`` (Chromium
    DevTools refuses DNS names); anything else raises PoolError before binding.
    At most ``max_connections`` connections are served at once (503 past
    that) and each request must arrive within ``request_read_seconds``.
    """

    daemon_threads = True
    max_connections = MAX_API_CONNECTIONS
    request_read_seconds = REQUEST_READ_SECONDS

    def reject_busy(self, sock):
        body = b'{"error":"busy","message":"too many connections"}'
        sock.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n"
                     b"Content-Length: %d\r\nRetry-After: 1\r\nConnection: close\r\n\r\n%s" % (len(body), body))

    def __init__(self, address, service, advertise_host=None, log_requests=True, phone_service=None):
        self.service = service
        self.phone_service = phone_service  # leases phones when configured (ops/phone-pool/phone_service.py)
        self.log_requests = log_requests
        host = address[0]
        if ":" in host:
            self.address_family = socket.AF_INET6
        self.advertise_host = require_advertise_host(
            advertise_host or (host if host not in ("", "0.0.0.0", "::") else DEFAULT_HOST))
        super().__init__(address, PoolHandler)


def _log(message):
    print(f"ocean-browser-pool: {message}", file=sys.stderr, flush=True)


def _alias_module():
    """Make ``import pool_service`` name this module even when it runs as a script.

    The sibling modules (gateway, desktop_actions, the phone pool) import it by
    name; without this a script run would load a second copy with its own
    ``PoolError`` class, and refusals raised there would not be caught here.
    """
    sys.modules.setdefault("pool_service", sys.modules[__name__])


def _sweep(service, stop, interval):
    """Every ``interval`` seconds until ``stop`` is set: expire idle leases, then reconcile; never dies on a failure.

    ``recover_runtime`` comes first: with the runtime down the rest can only fail.
    ``reconcile`` removes orphans and ends leases whose box exited or
    vanished, and retries anything an earlier removal left behind.
    ``check_isolation_if_due`` re-proves box isolation every
    ISOLATION_CHECK_SECONDS, and every pass while it is failing.
    """
    while not stop.wait(interval):
        for step in ("recover_runtime", "expire_idle", "reconcile", "check_isolation_if_due"):
            try:
                getattr(service, step)()
            except PoolError as exc:
                _log(f"{step} failed, retrying next sweep: {exc.message}")
            except Exception:  # noqa: BLE001 - keep sweeping
                _log(f"{step} failed, retrying next sweep")


def serve(server, sweep_seconds=60, gateway=None):
    """Serve until SIGINT or SIGTERM, then stop the sweeper and gateway and drain the pool; returns an exit code."""
    stop = threading.Event()
    services = [server.service] + ([server.phone_service] if server.phone_service is not None else [])
    sweepers = [threading.Thread(target=_sweep, args=(service, stop, sweep_seconds), daemon=True)
                for service in services]

    def on_signal(signum, _frame):
        _log(f"signal {signum}: draining")
        threading.Thread(target=server.shutdown, daemon=True).start()

    previous = {sig: signal.signal(sig, on_signal) for sig in (signal.SIGINT, signal.SIGTERM)}
    status = 0
    try:
        for sweeper in sweepers:
            sweeper.start()
        server.serve_forever()
    finally:
        stop.set()
        # Bounded: a sweep stuck on a hung runtime must not push the drain past launchd's exit timeout.
        # drain() is safe alongside a late sweep step (busy sessions and identity checks).
        join_by = time.monotonic() + SWEEP_JOIN_SECONDS
        for sweeper in sweepers:
            sweeper.join(max(0.0, join_by - time.monotonic()))
        if gateway is not None:
            gateway.shutdown()
            gateway.server_close()
        for service in services:
            try:
                service.drain()
            except PoolError as exc:
                _log(f"drain failed: {exc.message}")
                status = 1
        server.server_close()
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    return status


def _fresh(path, seconds):
    """True when ``path`` exists and was modified less than ``seconds`` ago."""
    try:
        return 0 <= time.time() - path.stat().st_mtime < seconds
    except OSError:
        return False


def _install_running():
    """True while the installer holds its lock; a lock older than INSTALL_LOCK_STALE_SECONDS does not count."""
    return _fresh(INSTALL_LOCK, INSTALL_LOCK_STALE_SECONDS)


def _command_running(command):
    """True when a process with exactly this command line runs (the service's own line only contains it)."""
    pattern = "^([^ ]*/)?" + re.sub(r"([][.*^$()+?{}|\\])", r"\\\1", " ".join(command)) + "$"
    try:
        return subprocess.run(["pgrep", "-f", pattern], capture_output=True, timeout=10).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def reconcile_or_start(service, runtime):
    """``service.reconcile()``, starting the runtime if it does not answer (the host may have just booted)."""
    try:
        return service.reconcile()
    except PoolError:
        if runtime.answers() or not runtime.start_engine():
            raise
    _log("runtime was down: it answers again")
    return service.reconcile()


def primary_ipv4():
    """The pool host's source address for its default route (no packet is sent), or None."""
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.connect(("192.0.2.1", 9))  # TEST-NET-1: only picks a route
            return sock.getsockname()[0]
    except OSError:
        return None


def isolation_targets(server, gateway):
    """``host:port`` targets a box must NOT reach, plus the canary listeners opened for them.

    - 192.168.5.2:<canary on 127.0.0.1>: Lima's host gateway is the pool
      host's loopback, where every box's published CDP/VNC ports live (B1).
    - <advertise IP>:<API port> and :<gateway port> when that IP is not
      loopback (the tailnet path, 100.64.0.0/10 on Tailscale).
    - <primary LAN IPv4>:<canary> when it is private or shared (RFC1918 /
      100.64/10): the LAN path. Real listeners make a connect a proof.
    """
    canaries, targets = [], []
    loop = open_canary("127.0.0.1")
    canaries.append(loop)
    targets.append(f"{LIMA_HOST_GATEWAY}:{loop.getsockname()[1]}")
    advertise = server.advertise_host.strip("[]")
    if advertise != "localhost" and not ipaddress.ip_address(advertise).is_loopback:
        targets.append(f"{_url_host(advertise)}:{server.server_address[1]}")
        if gateway is not None:
            targets.append(f"{_url_host(advertise)}:{gateway.server_address[1]}")
    lan = primary_ipv4()
    if lan and lan != advertise and (ipaddress.ip_address(lan).is_private or ipaddress.ip_address(lan) in SHARED_SPACE) \
            and not ipaddress.ip_address(lan).is_loopback:
        try:
            canary = open_canary(lan)
        except OSError:
            canary = None
        if canary is not None:
            canaries.append(canary)
            targets.append(f"{lan}:{canary.getsockname()[1]}")
    return targets, canaries


def open_canary(host):
    """A listener on ``host`` that accepts and closes at once; the isolation probe must not reach it."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind((host, 0))
    sock.listen(16)

    def accept_forever():
        while True:
            try:
                conn, _ = sock.accept()
            except OSError:
                return
            conn.close()

    threading.Thread(target=accept_forever, name="browser-pool-canary", daemon=True).start()
    return sock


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
    parser.add_argument("--gateway-host", default=env.get("OCEAN_BROWSER_POOL_GATEWAY_HOST"),
                        help="session gateway bind address (default: the advertise host)")
    parser.add_argument("--gateway-port", type=int,
                        default=env.get("OCEAN_BROWSER_POOL_GATEWAY_PORT", str(DEFAULT_GATEWAY_PORT)),
                        help=f"session gateway port (default {DEFAULT_GATEWAY_PORT}; 0 picks a free port)")
    parser.add_argument("--no-gateway", action="store_true",
                        help="no session gateway: lease links point at the pool host's loopback ports")
    parser.add_argument("--egress-fix-command", default=env.get("OCEAN_BROWSER_POOL_EGRESS_FIX"),
                        help="command that (re)applies the VM egress firewall when the isolation probe finds a leak")
    parser.add_argument("--runtime-start-command", default=env.get("OCEAN_BROWSER_POOL_RUNTIME_START"),
                        help="command that starts the VM Docker runs in when the runtime does not answer")
    parser.add_argument("--runtime-stop-command", default=env.get("OCEAN_BROWSER_POOL_RUNTIME_STOP"),
                        help="command that stops that VM by force when starting it did not bring Docker back")
    parser.add_argument("--no-isolation-check", action="store_true",
                        help="lease without proving that boxes cannot reach the pool host (development only)")
    parser.add_argument("--phone-docker", default=env.get("OCEAN_PHONE_POOL_DOCKER"),
                        help="docker command prefix of the phone runtime, e.g. 'docker --context colima-ocean-phones'; "
                             "without it the pool leases no phones (kind=phone answers 503 phone_unavailable)")
    parser.add_argument("--phone-max-sessions", type=int, default=None, help="phones leased at once (default 4)")
    parser.add_argument("--phone-min-free-gb", type=float, default=None,
                        help="free-disk floor of the phone runtime in GB (default 10)")
    parser.add_argument("--phone-apk-root", default=env.get("OCEAN_PHONE_POOL_APK_ROOT"),
                        help="the only directory install_apk installs from (default: installs are refused)")
    parser.add_argument("--phone-egress-fix-command", default=env.get("OCEAN_PHONE_POOL_EGRESS_FIX"),
                        help="command that (re)applies the phone VM's egress firewall when its probe finds a leak")
    args = parser.parse_args(argv)
    try:
        token = require_token(args.token)
    except PoolError as exc:
        parser.error(f"--token / OCEAN_BROWSER_POOL_TOKEN: {exc.message}")
    # Children (the docker CLI, the egress-fix command) inherit os.environ: they never need the token.
    os.environ.pop("OCEAN_BROWSER_POOL_TOKEN", None)
    docker = shlex.split(args.docker)
    if not docker:
        parser.error("--docker must name a command")

    runtime = DockerRuntime(docker, image=args.image, job=args.job_label,
                            egress_fix_command=shlex.split(args.egress_fix_command or ""),
                            start_command=shlex.split(args.runtime_start_command or ""),
                            stop_command=shlex.split(args.runtime_stop_command or ""))
    service = PoolService(runtime, token, args.seed_root, max_sessions=args.max_sessions,
                          ttl_seconds=args.ttl_seconds, min_free_gb=args.min_free_gb)
    phones = None
    phone_docker = shlex.split(args.phone_docker or "")
    if phone_docker:
        _alias_module()  # the phone modules import this module by name
        sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "phone-pool"))
        import phone_service
        limits = {name: value for name, value in (("max_sessions", args.phone_max_sessions),
                                                  ("min_free_gb", args.phone_min_free_gb)) if value is not None}
        phones = phone_service.build(phone_docker, token, apk_root=args.phone_apk_root,
                                     egress_fix_command=shlex.split(args.phone_egress_fix_command or ""),
                                     ttl_seconds=args.ttl_seconds, **limits)
    try:
        server = PoolHTTPServer((args.host, args.port), service, args.advertise_host, phone_service=phones)
    except PoolError as exc:
        parser.error(f"--advertise-host / OCEAN_BROWSER_POOL_ADVERTISE_HOST: {exc.message}")
    except OSError as exc:
        _log(f"cannot bind {args.host}:{args.port}: {exc.strerror or exc}")
        return 1
    gateway = None
    if not args.no_gateway:
        gateway_host = args.gateway_host or server.advertise_host
        _alias_module()  # gateway.py imports this module by name
        from gateway import start_gateway
        try:
            gateway = start_gateway(service, require_advertise_host(gateway_host), args.gateway_port)
        except PoolError as exc:
            server.server_close()
            parser.error(f"--gateway-host / OCEAN_BROWSER_POOL_GATEWAY_HOST: {exc.message}")
        except OSError as exc:
            _log(f"cannot bind the gateway on {gateway_host}:{args.gateway_port}: {exc.strerror or exc}")
            server.server_close()
            return 1
        if phones is not None:
            gateway.phone_service = phones
            phones.gateway_port = service.gateway_port
    try:
        removed = reconcile_or_start(service, runtime)
    except PoolError as exc:
        _log(f"runtime unreachable: {exc.message}")
        if gateway is not None:
            gateway.shutdown()
            gateway.server_close()
        server.server_close()
        return 1
    if phones is not None:
        # A phone runtime that is down must not stop desktops: phones refuse closed (503) and every
        # sweep retries the reconcile until the runtime answers again.
        try:
            _log(f"phone runtime ready (removed {phones.reconcile()} orphaned phone sessions)")
        except PoolError as exc:
            _log(f"phone runtime unreachable, refusing phone leases until it answers: {exc.message}")
    host, port = server.server_address[:2]
    canaries = []
    try:
        if not args.no_isolation_check:
            targets, canaries = isolation_targets(server, gateway)
            for name, checked in (("isolation", service), ("phone isolation", phones)):
                if checked is None:
                    continue
                checked.configure_isolation(targets)
                result = checked.check_isolation()
                _log(f"{name} {'ok' if result['ok'] else 'FAILED, refusing leases'}: {result['detail']}")
        via = f"; gateway on {_url_host(gateway.server_address[0])}:{gateway.server_address[1]}" if gateway else ""
        _log(f"listening on {_url_host(host)}:{port}{via} (removed {removed} orphaned containers)")
        return serve(server, gateway=gateway)
    finally:
        for canary in canaries:
            # Linux keeps listening while a thread waits in accept(); this wakes it. macOS refuses it and needs no help.
            with contextlib.suppress(OSError):
                canary.shutdown(socket.SHUT_RDWR)
            canary.close()


if __name__ == "__main__":
    sys.exit(main())
