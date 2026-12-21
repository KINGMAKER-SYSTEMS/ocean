#!/usr/bin/env python3
"""Phone pool: the Docker runtime for disposable per-session Android phones.

Each phone session is two containers on their own Docker network:

* the phone: a pinned redroid (Android in a container) image, privileged
  because redroid needs the VM's binder devices; its ``/data`` is a named
  volume, never a host mount;
* the viewer: an unprivileged sidecar that joins the phone's network
  namespace and runs adb, scrcpy on Xvfb, x11vnc and noVNC, the same watch
  path as the browser pool's desktops.

``PhoneRuntime`` offers the same ``create`` / ``remove`` / ``list_containers``
/ ``disk_free_gb`` duck type as ``DockerRuntime``, so an unchanged
``PoolService`` leases phones. Agent input is built by ``phone_actions`` and
run by ``phone_runner`` with adb inside the viewer, so adbd never leaves the
phone's network.
See docs/specs/2026-12-21-ocean-vm-phone-box.md.
"""

from __future__ import annotations

import sys
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "browser-pool"))

import pool_service as pool  # noqa: E402  (browser-pool has a hyphen; not a package)

# Image and container contract. Change the images and these together.
PHONE_IMAGE = "redroid/redroid:14.0.0_64only-240527"
VIEWER_IMAGE = "ocean-phone-viewer:latest"
PHONE_MEMORY = "3g"
PHONE_CPUS = "2"
VIEWER_MEMORY = "512m"
VIEWER_CPUS = "0.5"
VIEWER_RESTARTS = 5
ADB_PORT = 5555
VNC_PORT = 6080
SCREEN_WIDTH = 720
SCREEN_HEIGHT = 1280
SCREEN_DPI = 320
SCREEN_FPS = 15
DATA_TARGET = "/data"
DEFAULT_JOB = "ocean-phone-pool"
SESSION_LABEL = "ocean.phone-pool.session"
ROLE_LABEL = "ocean.phone-pool.role"
PHONE_PREFIX = "ocean-phone-"
VIEWER_PREFIX = "ocean-phone-view-"
NETWORK_PREFIX = "ocean-phone-net-"
VOLUME_PREFIX = "ocean-phone-data-"
DEFAULT_MAX_SESSIONS = 4
ADB_SERIAL = f"127.0.0.1:{ADB_PORT}"
LIST_FORMAT = '{{.ID}}\t{{.Label "%s"}}\t{{.Label "%s"}}\t{{.Ports}}' % (SESSION_LABEL, ROLE_LABEL)

@dataclass
class PhoneContainer:
    """One phone session: the phone and viewer containers and the phone's loopback host ports."""

    session_id: str
    container_id: str
    viewer_id: str
    adb_port: int
    vnc_port: int


def volume_for(session_id):
    """Named volume that holds the phone's /data."""
    return VOLUME_PREFIX + session_id


def network_for(session_id):
    """The session's own Docker network; never the default bridge."""
    return NETWORK_PREFIX + session_id


class PhoneRuntime(pool.DockerRuntime):
    """Runs phone sessions through the ``docker`` command line; ``PoolService`` never sees Docker."""

    def __init__(self, command=("docker",), image=PHONE_IMAGE, viewer_image=VIEWER_IMAGE,
                 job=DEFAULT_JOB, timeout=180.0):
        super().__init__(command, image=image, job=job, timeout=timeout)
        self.viewer_image = viewer_image

    def _labels(self, session_id, role=None):
        labels = ["--label", f"{pool.JOB_LABEL}={self.job}", "--label", f"{SESSION_LABEL}={session_id}"]
        if role is not None:
            labels += ["--label", f"{ROLE_LABEL}={role}"]
        return labels

    # Container contract -----------------------------------------------------

    def network_args(self, session_id):
        return ["network", "create", *self._labels(session_id), network_for(session_id)]

    def phone_run_args(self, session_id):
        """Exact ``docker run`` arguments for the phone.

        Privileged because redroid opens the VM's binder devices; ports go to
        ephemeral loopback host ports only; /data is a named volume.
        """
        return [
            "run", "--detach",
            "--name", PHONE_PREFIX + session_id,
            *self._labels(session_id, "phone"),
            "--privileged",
            "--network", network_for(session_id),
            "--memory", PHONE_MEMORY,
            "--memory-swap", PHONE_MEMORY,
            "--cpus", PHONE_CPUS,
            "--publish", f"127.0.0.1::{ADB_PORT}",
            "--publish", f"127.0.0.1::{VNC_PORT}",
            "--mount", f"type=volume,source={volume_for(session_id)},target={DATA_TARGET}",
            self.image,
            f"androidboot.redroid_width={SCREEN_WIDTH}",
            f"androidboot.redroid_height={SCREEN_HEIGHT}",
            f"androidboot.redroid_dpi={SCREEN_DPI}",
            f"androidboot.redroid_fps={SCREEN_FPS}",
            "androidboot.redroid_gpu_mode=guest",
            "androidboot.use_memfd=true",
        ]

    def viewer_run_args(self, session_id):
        """Exact ``docker run`` arguments for the viewer.

        Joins the phone's network namespace (so adb reaches 127.0.0.1:5555
        and the phone's published 6080 reaches noVNC), has no capabilities,
        and restarts itself if scrcpy loses the device.
        """
        return [
            "run", "--detach",
            "--name", VIEWER_PREFIX + session_id,
            *self._labels(session_id, "viewer"),
            "--network", f"container:{PHONE_PREFIX}{session_id}",
            "--restart", f"on-failure:{VIEWER_RESTARTS}",
            "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges",
            "--memory", VIEWER_MEMORY,
            "--cpus", VIEWER_CPUS,
            "--tmpfs", "/tmp",
            "--env", f"PHONE_SERIAL={ADB_SERIAL}",
            "--env", f"PHONE_SCREEN={SCREEN_WIDTH}x{SCREEN_HEIGHT}",
            self.viewer_image,
        ]

    def create(self, session_id, headful=False, seed_profile=None):
        """Create the network and volume, start the phone, then its viewer.

        Any failure after the first resource exists removes everything the
        session created before it propagates.
        """
        if seed_profile is not None:
            raise pool.PoolError(400, "seed_unsupported", "phones do not take a seed profile")
        self.run(*self.network_args(session_id))
        try:
            self.run("volume", "create", *self._labels(session_id), volume_for(session_id))
            phone_id = self.run(*self.phone_run_args(session_id)).stdout.strip()
            if not phone_id:
                raise pool.RuntimeUnavailable("docker run returned no phone container id")
            viewer_id = self.run(*self.viewer_run_args(session_id)).stdout.strip()
            if not viewer_id:
                raise pool.RuntimeUnavailable("docker run returned no viewer container id")
            return PhoneContainer(
                session_id,
                phone_id,
                viewer_id,
                self._host_port(phone_id, ADB_PORT),
                self._host_port(phone_id, VNC_PORT),
            )
        except Exception:
            self.discard(session_id)
            raise

    def discard(self, session_id):
        """Best-effort teardown by name after a failed launch; never raises."""
        try:
            self._teardown(VIEWER_PREFIX + session_id, PHONE_PREFIX + session_id, session_id)
        except pool.PoolError:
            pass

    def _teardown(self, viewer, phone, session_id):
        # The viewer shares the phone's network namespace, so it goes first.
        if viewer:
            self.run("rm", "--force", viewer, check=False)
        if phone:
            self.run("rm", "--force", phone, check=False)
        self.run("network", "rm", network_for(session_id), check=False)
        self.run("volume", "rm", volume_for(session_id), check=False)

    def _network_exists(self, network):
        text = self.run("network", "ls", "--filter", f"name={network}", "--format", "{{.Name}}").stdout
        return network in text.split()

    def remove(self, container):
        """Remove both containers, the network and the volume; succeed only once both are confirmed gone."""
        session_id = container.session_id
        self._teardown(container.viewer_id, container.container_id, session_id)
        if self._volume_exists(volume_for(session_id)):
            raise pool.RuntimeUnavailable(f"volume {volume_for(session_id)} still present after removal")
        if self._network_exists(network_for(session_id)):
            raise pool.RuntimeUnavailable(f"network {network_for(session_id)} still present after removal")

    def list_containers(self):
        """One record per session that has any labelled phone or viewer container."""
        text = self.run(
            "ps", "--all",
            "--filter", f"label={SESSION_LABEL}",
            "--filter", f"label={pool.JOB_LABEL}={self.job}",
            "--format", LIST_FORMAT,
        ).stdout
        sessions = {}
        for line in text.splitlines():
            fields = line.split("\t")
            if len(fields) != 4:
                continue
            container_id, session_id, role, ports = fields
            record = sessions.setdefault(session_id, PhoneContainer(session_id, "", "", 0, 0))
            if role == "phone":
                host = pool._host_ports(ports)
                record.container_id = container_id
                record.adb_port = host.get(ADB_PORT, 0)
                record.vnc_port = host.get(VNC_PORT, 0)
            elif role == "viewer":
                record.viewer_id = container_id
        return list(sessions.values())


def phone_pool(command=("docker",), token=None, seed_root=".", **kwargs):
    """A ``PoolService`` leasing phones: its own lease table, cap and TTL."""
    kwargs.setdefault("max_sessions", DEFAULT_MAX_SESSIONS)
    return pool.PoolService(PhoneRuntime(command), token, seed_root, **kwargs)
