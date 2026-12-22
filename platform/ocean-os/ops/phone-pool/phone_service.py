#!/usr/bin/env python3
"""Phones in the pool's HTTP service: the pooled runtime and the phone lease service.

The browser pool's HTTP layer (``ops/browser-pool/pool_service.py``) holds one
``PoolService`` for desktops and, when ``--phone-docker`` is given, one
``PhonePoolService`` for phones. It picks between them by ``kind``. Phones
have their own lease table, cap, disk floor, reaping and isolation check,
because they live in their own Docker context (the ``ocean-phones`` VM).

``PooledPhoneRuntime`` extends the prototype ``PhoneRuntime`` with what the
current ``PoolService`` expects from a runtime and the prototype predates:

* networks from the pool's range with ``obp-`` bridge names, so the VM egress
  firewall matches them exactly as it matches desktop boxes;
* ``create`` returns only once the phone has booted and reports its screen
  size (the size every later coordinate is checked against);
* listings that say whether both containers are still running, and network
  and volume listings by the phone labels, so ``reconcile`` reaps dead phones
  and orphaned resources;
* the disk and isolation probes run the viewer image (the phone image is
  Android and has neither ``df`` on its path nor Python).

Nothing here starts a process itself: Docker goes through ``self.run`` and
actions through the ``phone_runner`` runner, so tests swap both for fakes.
"""

from __future__ import annotations

import secrets
import sys
import time
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "browser-pool"))

import pool_service as pool  # noqa: E402  (browser-pool has a hyphen; not a package)

import phone_actions as actions  # noqa: E402
import phone_runner  # noqa: E402
import phone_runtime as phone  # noqa: E402
from phone_session import phone_session_document  # noqa: E402

DEFAULT_MIN_FREE_GB = 10
DEFAULT_READY_SECONDS = 150.0
READY_POLL_SECONDS = 2.0
STATE_LIST_FORMAT = '{{.ID}}\t{{.Label "%s"}}\t{{.Label "%s"}}\t{{.State}}\t{{.Ports}}' % (
    phone.SESSION_LABEL, phone.ROLE_LABEL)
NAME_LIST_FORMAT = '{{.Name}}\t{{.Label "%s"}}' % phone.SESSION_LABEL


@dataclass
class PooledPhone(phone.PhoneContainer):
    """A phone session as the pool tracks it: also whether it still runs and the screen it reported."""

    running: bool = True
    screen: dict | None = None  # {"width", "height"} as the device reported after boot


class PooledPhoneRuntime(phone.PhoneRuntime):
    """``PhoneRuntime`` with everything ``PoolService`` needs to lease, reap and isolate phones."""

    def __init__(self, command=("docker",), runner=None, ready_seconds=DEFAULT_READY_SECONDS,
                 egress_fix_command=None, sleep=time.sleep, **kwargs):
        super().__init__(command, **kwargs)
        self.runner = runner if runner is not None else phone_runner.DockerExecRunner(self.command)
        self.ready_seconds = ready_seconds
        self.egress_fix_command = tuple(egress_fix_command) if egress_fix_command else None
        self._sleep = sleep

    # Networks ---------------------------------------------------------------

    def _network_args(self, session_id, subnet_index):
        network = phone.network_for(session_id)
        return [
            "network", "create",
            "--subnet", f"{pool.NETWORK_SUBNET_PREFIX}.{subnet_index}.0/24",
            "--opt", f"com.docker.network.bridge.name={pool.bridge_for(network)}",
            *self._labels(session_id),
            network,
        ]

    def create_network(self, session_id):
        """Create the session's network on a free /24 of the pool range, trying a few random ones."""
        self._create_network(session_id)
        return phone.network_for(session_id)

    def _create_network(self, session_id):
        """Create the network; returns its gateway address (the VM's side of the bridge)."""
        for _ in range(pool.NETWORK_CREATE_ATTEMPTS):
            index = secrets.randbelow(256)
            if self.run(*self._network_args(session_id, index), check=False).returncode == 0:
                return f"{pool.NETWORK_SUBNET_PREFIX}.{index}.1"
        raise pool.RuntimeUnavailable(f"network {phone.network_for(session_id)} could not be created")

    def remove_network(self, session_id):
        """Remove the session's network; succeed only once it is confirmed gone."""
        network = phone.network_for(session_id)
        self.run("network", "rm", network, check=False)
        if self._network_exists(network):
            raise pool.RuntimeUnavailable(f"network {network} still present after removal")

    def remove_volume(self, session_id):
        """Remove the phone's data volume; succeed only once it is confirmed gone."""
        volume = phone.volume_for(session_id)
        self.run("volume", "rm", volume, check=False)
        if self._volume_exists(volume):
            raise pool.RuntimeUnavailable(f"volume {volume} still present after removal")

    def _list_labelled(self, kind, name_for):
        text = self.run(
            kind, "ls",
            "--filter", f"label={phone.SESSION_LABEL}",
            "--filter", f"label={pool.JOB_LABEL}={self.job}",
            "--format", NAME_LIST_FORMAT,
        ).stdout
        sessions = []
        for line in text.splitlines():
            name, _, session_id = line.partition("\t")
            if session_id and name == name_for(session_id):
                sessions.append(session_id)
        return sessions

    def list_networks(self):
        """Session ids of every phone network carrying this pool's labels."""
        return self._list_labelled("network", phone.network_for)

    def list_volumes(self):
        """Session ids of every phone data volume carrying this pool's labels."""
        return self._list_labelled("volume", phone.volume_for)

    # Lifecycle ----------------------------------------------------------------

    def create(self, session_id, headful=False, seed_profile=None, vnc_passwords=None):
        """Start the phone and its viewer, hand over the VNC secrets, and wait until the phone has booted.

        Same steps and order as ``PhoneRuntime.create``, on a pool-range
        network. Returns a ``PooledPhone`` carrying the screen size the
        device reported. Any failure removes everything the session created.
        """
        if seed_profile is not None:
            raise pool.PoolError(400, "seed_unsupported", "phones do not take a seed profile")
        if vnc_passwords is None:
            vnc_passwords = phone.new_vnc_passwords()
        phone.vnc_passfile(*vnc_passwords)  # refuse malformed secrets before any docker call
        self.create_network(session_id)
        try:
            self.run("volume", "create", *self._labels(session_id), phone.volume_for(session_id))
            phone_id = self.run(*self.phone_run_args(session_id)).stdout.strip()
            if not phone_id:
                raise pool.RuntimeUnavailable("docker run returned no phone container id")
            viewer_id = self.run(*self.viewer_run_args(session_id)).stdout.strip()
            if not viewer_id:
                raise pool.RuntimeUnavailable("docker run returned no viewer container id")
            self._deliver_vnc_secrets(viewer_id, vnc_passwords)
            vnc_port = self._host_port(phone_id, phone.VNC_PORT)
            screen = self.wait_ready(viewer_id)
            return PooledPhone(session_id, phone_id, viewer_id, vnc_port, *vnc_passwords, screen=screen)
        except Exception:
            self.discard(session_id)
            raise

    def wait_ready(self, viewer_id):
        """Poll until the booted phone answers ``screen_size`` through the viewer; return that size."""
        probe = actions.Device(phone.ADB_SERIAL, 0, 0)
        deadline = time.monotonic() + self.ready_seconds
        while True:
            try:
                return phone_runner.perform(self.runner, viewer_id, probe, "screen_size")
            except pool.PoolError:
                pass
            if time.monotonic() >= deadline:
                raise pool.PoolError(503, "phone_not_ready", "the phone did not finish booting in time")
            self._sleep(READY_POLL_SECONDS)

    def list_containers(self):
        """One record per session with any labelled container; ``running`` only when both containers run."""
        text = self.run(
            "ps", "--all",
            "--filter", f"label={phone.SESSION_LABEL}",
            "--filter", f"label={pool.JOB_LABEL}={self.job}",
            "--format", STATE_LIST_FORMAT,
        ).stdout
        sessions, stopped = {}, set()
        for line in text.splitlines():
            fields = line.split("\t")
            if len(fields) != 5:
                continue
            container_id, session_id, role, state, ports = fields
            record = sessions.setdefault(session_id, PooledPhone(session_id, "", "", 0))
            if state != "running":
                stopped.add(session_id)
            if role == "phone":
                record.container_id = container_id
                record.vnc_port = pool._host_ports(ports).get(phone.VNC_PORT, 0)
            elif role == "viewer":
                record.viewer_id = container_id
        for record in sessions.values():
            record.running = bool(record.container_id and record.viewer_id) and record.session_id not in stopped
        return list(sessions.values())

    # Probes -------------------------------------------------------------------

    def disk_free_args(self):
        """Like the browser pool's, with the viewer image: the phone image is Android."""
        return [
            "run", "--rm", "--pull", "never", "--network", "none",
            "--label", f"{pool.JOB_LABEL}={self.job}",
            *pool.HARDENING, "--pids-limit", "16",
            "--entrypoint", "df",
            self.viewer_image,
            "-Pk", "/",
        ]

    def probe_isolation(self, probe_id, targets, egress=pool.EGRESS_CHECK_TARGET):
        """Probe from a throwaway viewer-image box on a fresh phone network; returns ``(leaks, egress_error)``.

        The same contract as the desktop runtime's probe: ``leaks`` are the
        targets (plus the network gateway's sshd) the box can connect to, and
        ``egress_error`` is None only when the box reached the internet.
        """
        gateway = self._create_network(probe_id)
        targets = [*targets, f"{gateway}:22"]
        try:
            output = self.run(
                "run", "--rm", "--pull", "never",
                "--network", phone.network_for(probe_id),
                "--label", f"{pool.JOB_LABEL}={self.job}",
                *pool.HARDENING, "--read-only", "--pids-limit", "16", "--memory", "128m",
                "--entrypoint", "python3",
                self.viewer_image, "-c", pool.PROBE_SCRIPT, egress, *targets,
            ).stdout
        finally:
            self.run("network", "rm", phone.network_for(probe_id), check=False)
        return pool.parse_probe_output(output, targets)


class PhonePoolService(pool.PoolService):
    """Leases phones and runs the phone action allow-list on them."""

    def __init__(self, runtime, token, apk_root=None, runner=None, **kwargs):
        kwargs.setdefault("max_sessions", phone.DEFAULT_MAX_SESSIONS)
        kwargs.setdefault("min_free_gb", DEFAULT_MIN_FREE_GB)
        # Phones take no seed profile, so the seed root is never read.
        super().__init__(runtime, token, Path(__file__).resolve().parent, **kwargs)
        self._apk_root = Path(apk_root).resolve() if apk_root else None
        self._runner = runner if runner is not None else getattr(runtime, "runner", None)

    def acquire(self, session_id, seed_profile=None, headful=False):
        """Lease a phone; a phone is always watchable and never takes a seed profile."""
        if seed_profile is not None:
            raise pool.PoolError(400, "seed_unsupported", "phones do not take a seed profile")
        return super().acquire(session_id, None, True)

    def _screen(self, lease):
        screen = getattr(lease.container, "screen", None) or {}
        return {"width": screen.get("width", phone.SCREEN_WIDTH), "height": screen.get("height", phone.SCREEN_HEIGHT),
                "dpi": phone.SCREEN_DPI}

    def session_document(self, lease, advertise_host):
        """The phone lease document (``phone_session_document``), through the gateway when one runs."""
        gateway = (self.gateway_port, lease.vnc_cap) if self.gateway_port is not None else None
        return phone_session_document(lease.container, lease.expires_at, advertise_host, self._screen(lease), gateway)

    def list_sessions(self, advertise_host):
        """Every launched phone lease, oldest first, with its noVNC links and ``kind``."""
        with self._lock:
            leases = sorted((l for l in self._leases.values() if l.container is not None),
                            key=lambda l: (l.created_at, l.session_id))
            sessions = []
            for lease in leases:
                document = self.session_document(lease, advertise_host)
                sessions.append({key: document[key] for key in
                                 ("kind", "session_id", "vnc_url", "vnc_view_url", "expires_at", "screen")})
            return {"sessions": sessions}

    def phone_action(self, session_id, action, params=None):
        """Run one allow-listed phone action (see ``phone_actions``); one at a time per phone.

        Returns None, a JSON-ready value, or PNG bytes for a screenshot.
        Refused like ``acquire`` while draining or while isolation is failing.
        """
        lease = self.action_lease(session_id)
        screen = self._screen(lease)
        device = actions.Device(phone.ADB_SERIAL, screen["width"], screen["height"], self._apk_root, False)
        actions.build_plan(device, action, params)  # refuse a bad request before waiting for the phone
        with lease.actions:
            self.require_action_allowed(lease)
            try:
                return phone_runner.perform(self._runner, lease.container.viewer_id, device, action, params)
            except pool.PoolError:
                raise
            except Exception as exc:
                raise pool.RuntimeUnavailable("the phone action could not run") from exc

    def summary(self):
        """The ``phone`` block of ``GET /health``.

        Built from what the service already knows: it never calls the phone
        runtime, so a slow or hung phone VM cannot slow the pool's health
        check. Disk is checked when a phone is leased (507 ``low_disk``).
        """
        with self._lock:
            draining, sessions, isolation = self._draining, len(self._leases), self._isolation
        if draining:
            status = "draining"
        elif isolation is not None and not isolation["ok"]:
            status = isolation["code"]
        else:
            status = "ok"
        return {"status": status, "sessions": sessions, "max_sessions": self.max_sessions}


def build(docker, token, apk_root=None, egress_fix_command=None, **kwargs):
    """The phone service for ``main()``: ``docker`` is the phone context's command prefix."""
    runtime = PooledPhoneRuntime(docker, egress_fix_command=egress_fix_command)
    return PhonePoolService(runtime, token, apk_root=apk_root, **kwargs)
