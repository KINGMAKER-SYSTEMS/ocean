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
run by ``phone_runner`` with adb inside the viewer.

adb exposure: redroid's adbd is unauthenticated and allows ``adb root``, so
its port is never published. The only published port is noVNC (6080, on
loopback). adbd listens on the phone's per-session network, which only the
phone and its viewer share. The VM itself can still route to that bridge,
but a VM shell already has docker, and so root, anyway. The pool host (the
Mac) has no published port and no route to it.

VNC secrets follow the browser pool's scheme: two distinct random
8-character passwords, sent over ``docker exec`` stdin into the viewer's
tmpfs. They are never in argv, the environment, ``docker inspect`` or the
logs. x11vnc deletes the file once it has read it. The runtime keeps them on
the ``PhoneContainer`` for the session document.
See docs/specs/2026-12-21-ocean-vm-phone-box.md.
"""

from __future__ import annotations

import re
import secrets
import string
import subprocess
import sys
from dataclasses import dataclass, field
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

# VNC secrets: the same shape as the browser pool (pool-http lane), so the
# later merge into PoolService is mechanical. The environment only names
# the tmpfs path; the secrets arrive over `docker exec` stdin.
VNC_SECRETS_ENV = "OCEAN_PHONE_VNC_SECRETS"
VNC_SECRETS_PATH = "/tmp/ocean-vnc-secrets"
VNC_PASSWORD_LENGTH = 8  # VNC authentication only uses the first 8 characters.
VNC_PASSWORD_ALPHABET = string.ascii_letters + string.digits
VNC_PASSWORD_PATTERN = re.compile(r"[A-Za-z0-9]{%d}" % VNC_PASSWORD_LENGTH)
VIEW_ONLY_MARKER = "__BEGIN_VIEWONLY__"


@dataclass
class PhoneContainer:
    """One phone session: both containers, the noVNC loopback host port and the VNC passwords."""

    session_id: str
    container_id: str
    viewer_id: str
    vnc_port: int
    vnc_password: str = field(default="", repr=False)
    view_password: str = field(default="", repr=False)

    @property
    def vnc_passwords(self):
        """(control, view-only)."""
        return self.vnc_password, self.view_password


def volume_for(session_id):
    """Named volume that holds the phone's /data."""
    return VOLUME_PREFIX + session_id


def network_for(session_id):
    """The session's own Docker network; never the default bridge."""
    return NETWORK_PREFIX + session_id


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


class PhoneRuntime(pool.DockerRuntime):
    """Runs phone sessions through the ``docker`` command line; ``PoolService`` never sees Docker."""

    def __init__(self, command=("docker",), image=PHONE_IMAGE, viewer_image=VIEWER_IMAGE,
                 job=DEFAULT_JOB, timeout=180.0):
        super().__init__(command, image=image, job=job, timeout=timeout)
        self.viewer_image = viewer_image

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
            raise pool.RuntimeUnavailable(f"docker {args[0] if args else ''} could not run") from exc
        if check and result.returncode != 0:
            raise pool.RuntimeUnavailable("docker " + " ".join(args[:2]) + f" exited {result.returncode}")
        return result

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

        Privileged because redroid opens the VM's binder devices. Only noVNC
        is published, and only to an ephemeral loopback host port; adbd's
        5555 is never published. /data is a named volume.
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
        and the phone's published 6080 reaches noVNC) and has no
        capabilities. There is no restart policy: tmpfs is emptied on
        restart, which would lose the VNC secrets. The entrypoint restarts
        scrcpy itself instead.
        """
        return [
            "run", "--detach",
            "--name", VIEWER_PREFIX + session_id,
            *self._labels(session_id, "viewer"),
            "--network", f"container:{PHONE_PREFIX}{session_id}",
            "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges",
            "--memory", VIEWER_MEMORY,
            "--cpus", VIEWER_CPUS,
            "--tmpfs", "/tmp",
            "--env", f"PHONE_SERIAL={ADB_SERIAL}",
            "--env", f"PHONE_SCREEN={SCREEN_WIDTH}x{SCREEN_HEIGHT}",
            "--env", f"{VNC_SECRETS_ENV}={VNC_SECRETS_PATH}",
            self.viewer_image,
        ]

    def _deliver_vnc_secrets(self, viewer_id, vnc_passwords):
        """Write the x11vnc password file into the viewer's tmpfs over stdin, atomically.

        Nothing secret is in argv, the environment or ``docker inspect``; the
        entrypoint waits for the file and x11vnc deletes it once read.
        """
        self.run(
            "exec", "--interactive", viewer_id,
            "sh", "-c", 'umask 077 && cat > "$1.part" && mv "$1.part" "$1"', "sh", VNC_SECRETS_PATH,
            input=vnc_passfile(*vnc_passwords),
        )

    def create(self, session_id, headful=False, seed_profile=None, vnc_passwords=None):
        """Create the network and volume, start the phone, then its viewer, then hand it the VNC secrets.

        ``vnc_passwords`` is the (control, view-only) pair for x11vnc. The
        browser pool's PoolService generates it; with today's PoolService it
        is None and the runtime generates it. Any failure after the first
        resource exists removes everything the session created before it
        propagates.
        """
        if seed_profile is not None:
            raise pool.PoolError(400, "seed_unsupported", "phones do not take a seed profile")
        if vnc_passwords is None:
            vnc_passwords = new_vnc_passwords()
        vnc_passfile(*vnc_passwords)  # refuse malformed secrets before any docker call
        self.run(*self.network_args(session_id))
        try:
            self.run("volume", "create", *self._labels(session_id), volume_for(session_id))
            phone_id = self.run(*self.phone_run_args(session_id)).stdout.strip()
            if not phone_id:
                raise pool.RuntimeUnavailable("docker run returned no phone container id")
            viewer_id = self.run(*self.viewer_run_args(session_id)).stdout.strip()
            if not viewer_id:
                raise pool.RuntimeUnavailable("docker run returned no viewer container id")
            self._deliver_vnc_secrets(viewer_id, vnc_passwords)
            return PhoneContainer(session_id, phone_id, viewer_id, self._host_port(phone_id, VNC_PORT),
                                  *vnc_passwords)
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
        """One record per session that has any labelled phone or viewer container (no secrets)."""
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
            record = sessions.setdefault(session_id, PhoneContainer(session_id, "", "", 0))
            if role == "phone":
                record.container_id = container_id
                record.vnc_port = pool._host_ports(ports).get(VNC_PORT, 0)
            elif role == "viewer":
                record.viewer_id = container_id
        return list(sessions.values())


def phone_pool(command=("docker",), token=None, seed_root=".", **kwargs):
    """A ``PoolService`` leasing phones: its own lease table, cap and TTL."""
    kwargs.setdefault("max_sessions", DEFAULT_MAX_SESSIONS)
    return pool.PoolService(PhoneRuntime(command), token, seed_root, **kwargs)
