"""Phone-pool runtime checks without Docker: the exact docker argv, teardown,
a lease round trip through the unchanged PoolService, and static contract
checks on the viewer image.

Run from platform/ocean-os:
    python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'
"""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import phone_runtime as phone  # noqa: E402  (import after sys.path)

pool = phone.pool
TOKEN = "pool-token-0123456789abcdef"
PASSWORDS = ("Ctrl1234", "View5678")
CONTAINER = phone.PhoneContainer("s1", "cid-phone", "cid-view", 42000, *PASSWORDS)


class FakeDocker:
    """Captures every docker argv; answers from a table keyed by the first two args (a list answers in turn)."""

    def __init__(self, test):
        self.calls = []
        self.inputs = []
        self.answers = {}
        patcher = patch.object(subprocess, "run", side_effect=self._run)
        patcher.start()
        test.addCleanup(patcher.stop)

    def _run(self, command, **kwargs):
        self.calls.append(command)
        self.inputs.append(kwargs.get("input"))
        key = ("port", command[-2], command[-1]) if command[1] == "port" else tuple(command[1:3])
        reply = self.answers.get(key, ("", 0))
        if isinstance(reply, list):
            reply = reply.pop(0)
        if isinstance(reply, Exception):
            raise reply
        stdout, code = reply
        return subprocess.CompletedProcess(command, code, stdout, "")


class RunArgsTests(unittest.TestCase):
    def setUp(self):
        self.runtime = phone.PhoneRuntime(("docker", "--context", "colima-ocean-phones"))

    def test_phone_run_args_exact(self):
        self.assertEqual(
            self.runtime.phone_run_args("s1"),
            [
                "run", "--detach",
                "--name", "ocean-phone-s1",
                "--label", "agentsworld.job=ocean-phone-pool",
                "--label", "ocean.phone-pool.session=s1",
                "--label", "ocean.phone-pool.role=phone",
                "--privileged",
                "--network", "ocean-phone-net-s1",
                "--memory", "3g",
                "--memory-swap", "3g",
                "--cpus", "2",
                "--publish", "127.0.0.1::6080",
                "--mount", "type=volume,source=ocean-phone-data-s1,target=/data",
                "redroid/redroid:14.0.0_64only-240527",
                "androidboot.redroid_width=720",
                "androidboot.redroid_height=1280",
                "androidboot.redroid_dpi=320",
                "androidboot.redroid_fps=15",
                "androidboot.redroid_gpu_mode=guest",
                "androidboot.use_memfd=true",
            ],
        )

    def test_viewer_run_args_exact(self):
        self.assertEqual(
            self.runtime.viewer_run_args("s1"),
            [
                "run", "--detach",
                "--name", "ocean-phone-view-s1",
                "--label", "agentsworld.job=ocean-phone-pool",
                "--label", "ocean.phone-pool.session=s1",
                "--label", "ocean.phone-pool.role=viewer",
                "--network", "container:ocean-phone-s1",
                "--cap-drop", "ALL",
                "--security-opt", "no-new-privileges",
                "--memory", "512m",
                "--cpus", "0.5",
                "--tmpfs", "/tmp",
                "--env", "PHONE_SERIAL=127.0.0.1:5555",
                "--env", "PHONE_SCREEN=720x1280",
                "--env", "OCEAN_PHONE_VNC_SECRETS=/tmp/ocean-vnc-secrets",
                "ocean-phone-viewer:latest",
            ],
        )

    def test_no_host_mounts_default_bridge_or_public_ports(self):
        for args in (self.runtime.phone_run_args("s1"), self.runtime.viewer_run_args("s1")):
            self.assertNotIn("--volume", args)
            self.assertNotIn("-v", args)
            self.assertFalse(any("source=/" in a or (a.startswith("/") and ":" in a) for a in args))
            self.assertIn("--network", args)
            self.assertNotIn("bridge", args)
            for i, a in enumerate(args):
                if a == "--publish":
                    self.assertTrue(args[i + 1].startswith("127.0.0.1::"), args[i + 1])
        self.assertNotIn("--privileged", self.runtime.viewer_run_args("s1"))
        self.assertNotIn("--publish", self.runtime.viewer_run_args("s1"))

    def test_adb_is_never_published(self):
        # Unauthenticated root adb must not reach the pool host: only noVNC is published.
        for args in (self.runtime.phone_run_args("s1"), self.runtime.viewer_run_args("s1")):
            for flag in ("--publish-all", "-P", "--network=host", "host"):
                self.assertNotIn(flag, args)
            published = [args[i + 1] for i, a in enumerate(args) if a in ("--publish", "-p")]
            published += [a.split("=", 1)[1] for a in args if a.startswith("--publish=")]
            for spec in published:
                self.assertNotIn(str(phone.ADB_PORT), spec)
                self.assertEqual(spec, f"127.0.0.1::{phone.VNC_PORT}")
            self.assertFalse(any(str(phone.ADB_PORT) in a and "publish" in a for a in args))
        self.assertFalse(hasattr(phone.PhoneContainer("s", "", "", 0), "adb_port"))

    def test_contract_constants(self):
        self.assertEqual(phone.DEFAULT_MAX_SESSIONS, 4)
        self.assertEqual((phone.ADB_PORT, phone.VNC_PORT), (5555, 6080))
        self.assertEqual(phone.volume_for("s1"), "ocean-phone-data-s1")
        self.assertEqual(phone.network_for("s1"), "ocean-phone-net-s1")
        # Not the browser pool's labels, so neither pool's reconcile removes the other's containers.
        self.assertNotEqual(phone.SESSION_LABEL, pool.SESSION_LABEL)
        self.assertNotEqual(phone.DEFAULT_JOB, pool.DEFAULT_JOB)


class LifecycleTests(unittest.TestCase):
    def setUp(self):
        self.docker = FakeDocker(self)
        self.runtime = phone.PhoneRuntime()
        self.docker.answers[("run", "--detach")] = [("cid-phone\n", 0), ("cid-view\n", 0)]
        self.docker.answers[("port", "cid-phone", "6080/tcp")] = ("127.0.0.1:42000\n", 0)

    def test_create_order_ports_and_secret_delivery(self):
        container = self.runtime.create("s1", vnc_passwords=PASSWORDS)
        self.assertEqual(container, CONTAINER)
        self.assertEqual(container.vnc_passwords, PASSWORDS)
        verbs = [tuple(c[1:3]) for c in self.docker.calls]
        self.assertEqual(
            verbs,
            [("network", "create"), ("volume", "create"), ("run", "--detach"), ("run", "--detach"),
             ("exec", "--interactive"), ("port", "cid-phone")],
        )
        self.assertEqual(self.docker.calls[2][1:], self.runtime.phone_run_args("s1"))
        self.assertEqual(self.docker.calls[3][1:], self.runtime.viewer_run_args("s1"))
        self.assertEqual(self.docker.calls[4][1:4], ["exec", "--interactive", "cid-view"])
        # The secrets travel only on stdin, as an x11vnc password file.
        self.assertEqual(self.docker.inputs[4], "Ctrl1234\n__BEGIN_VIEWONLY__\nView5678\n")
        for argv in self.docker.calls:
            for secret in PASSWORDS:
                self.assertFalse(any(secret in a for a in argv), argv)
        self.assertNotIn("Ctrl1234", repr(container))

    def test_create_generates_distinct_passwords_when_the_pool_gives_none(self):
        container = self.runtime.create("s1")
        control, view = container.vnc_passwords
        self.assertNotEqual(control, view)
        for password in (control, view):
            self.assertRegex(password, r"\A[A-Za-z0-9]{8}\Z")
        self.assertEqual(self.docker.inputs[4], phone.vnc_passfile(control, view))

    def test_malformed_passwords_are_refused_before_docker_runs(self):
        for bad in (("same1234", "same1234"), ("short", "View5678"), ("Ctrl1234", "View 678")):
            with self.assertRaises(ValueError):
                self.runtime.create("s1", vnc_passwords=bad)
        self.assertEqual(self.docker.calls, [])

    def test_failed_secret_delivery_tears_down_everything(self):
        self.docker.answers[("exec", "--interactive")] = ("", 1)
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.create("s1", vnc_passwords=PASSWORDS)
        self.assertEqual(self.docker.calls[-4][1:], ["rm", "--force", "ocean-phone-view-s1"])

    def test_seed_profile_is_refused_before_docker_runs(self):
        with self.assertRaises(pool.PoolError) as caught:
            self.runtime.create("s1", seed_profile="/anything")
        self.assertEqual((caught.exception.status, caught.exception.code), (400, "seed_unsupported"))
        self.assertEqual(self.docker.calls, [])

    def test_failed_viewer_tears_down_everything(self):
        self.docker.answers[("run", "--detach")] = [("cid-phone\n", 0), ("", 125)]
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.create("s1")
        teardown = [c[1:] for c in self.docker.calls[-4:]]
        self.assertEqual(
            teardown,
            [["rm", "--force", "ocean-phone-view-s1"], ["rm", "--force", "ocean-phone-s1"],
             ["network", "rm", "ocean-phone-net-s1"], ["volume", "rm", "ocean-phone-data-s1"]],
        )

    def test_remove_tears_down_viewer_first_and_confirms_volume_and_network_gone(self):
        self.runtime.remove(CONTAINER)
        self.assertEqual(
            [c[1:] for c in self.docker.calls[:4]],
            [["rm", "--force", "cid-view"], ["rm", "--force", "cid-phone"],
             ["network", "rm", "ocean-phone-net-s1"], ["volume", "rm", "ocean-phone-data-s1"]],
        )
        self.assertEqual([tuple(c[1:3]) for c in self.docker.calls[4:]], [("volume", "ls"), ("network", "ls")])

    def test_remove_fails_while_volume_or_network_remains(self):
        self.docker.answers[("volume", "ls")] = ("ocean-phone-data-s1\n", 0)
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.remove(CONTAINER)
        self.docker.answers[("volume", "ls")] = ("", 0)
        self.docker.answers[("network", "ls")] = ("ocean-phone-net-s1\n", 0)
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.remove(CONTAINER)

    def test_list_containers_groups_by_session_and_keeps_orphan_viewers(self):
        self.docker.answers[("ps", "--all")] = (
            "cid-phone\ts1\tphone\t127.0.0.1:41000->5555/tcp, 127.0.0.1:42000->6080/tcp\n"
            "cid-view\ts1\tviewer\t\n"
            "cid-lone\ts2\tviewer\t\n"
            "garbage line\n",
            0,
        )
        records = {r.session_id: r for r in self.runtime.list_containers()}
        self.assertEqual(records["s1"], phone.PhoneContainer("s1", "cid-phone", "cid-view", 42000))
        self.assertEqual(records["s2"], phone.PhoneContainer("s2", "", "cid-lone", 0))
        self.assertIn("label=agentsworld.job=ocean-phone-pool", self.docker.calls[0])

    def test_orphan_viewer_removal_skips_the_missing_phone(self):
        self.runtime.remove(phone.PhoneContainer("s2", "", "cid-lone", 0))
        self.assertEqual(self.docker.calls[0][1:], ["rm", "--force", "cid-lone"])
        self.assertEqual(self.docker.calls[1][1:3], ["network", "rm"])


class PoolRoundTripTests(unittest.TestCase):
    def test_unchanged_pool_service_leases_and_releases_a_phone(self):
        docker = FakeDocker(self)
        docker.answers[("run", "--detach")] = [("cid-phone\n", 0), ("cid-view\n", 0)]
        docker.answers[("port", "cid-phone", "6080/tcp")] = ("127.0.0.1:42000\n", 0)
        # The pool measures free disk with `df` in a throwaway container (KiB columns).
        docker.answers[("run", "--rm")] = ("Filesystem 1024-blocks Used Available Capacity Mounted on\n"
                                           "overlay 209715200 1 104857600 1% /\n", 0)
        with tempfile.TemporaryDirectory() as seeds:
            service = phone.phone_pool(token=TOKEN, seed_root=seeds)
            self.assertEqual(service.max_sessions, 4)
            lease = service.acquire("s1")
            self.assertEqual(lease.container.vnc_port, 42000)
            service.release("s1")
        self.assertIn(["docker", "volume", "rm", "ocean-phone-data-s1"], docker.calls)
        self.assertIsNone(service.lease("s1"))


class ViewerImageContract(unittest.TestCase):
    def setUp(self):
        self.dockerfile = (HERE / "Dockerfile").read_text(encoding="utf-8")
        self.entrypoint = (HERE / "entrypoint.sh").read_text(encoding="utf-8")

    def test_scrcpy_server_is_checksum_verified_and_required(self):
        self.assertIn('test -n "${SCRCPY_SERVER_SHA256}"', self.dockerfile)
        self.assertIn("sha256sum -c -", self.dockerfile)
        self.assertEqual(self.dockerfile.count("apt-get install"), 1)
        self.assertIn("USER viewer", self.dockerfile)
        for marker in ("VOLUME", "ADD http", "PASSWORD=", "TOKEN="):
            self.assertNotIn(marker, self.dockerfile)

    def test_passfile_gives_the_view_password_no_control(self):
        # Read the file the way x11vnc -passwdfile does: lines after the marker are view-only.
        for _ in range(50):
            control, view = phone.new_vnc_passwords()
            lines = phone.vnc_passfile(control, view).splitlines()
            marker = lines.index("__BEGIN_VIEWONLY__")
            full, view_only = set(lines[:marker]), set(lines[marker + 1:])
            self.assertEqual((full, view_only), ({control}, {view}))
            # VNC compares only 8 characters, so the two must differ within them.
            self.assertNotEqual(control[:8], view[:8])

    def test_entrypoint_refuses_secrets_outside_tmp(self):
        # Run the real entrypoint with only its tmpfs probe stubbed; it must stop at the secrets check.
        with tempfile.TemporaryDirectory() as stubs:
            awk = Path(stubs) / "awk"
            awk.write_text("#!/bin/sh\nexit 0\n")
            awk.chmod(0o755)
            for value in (None, "/etc/passwd", "/tmp/../etc/passwd", "relative"):
                env = {"PATH": f"{stubs}:/usr/bin:/bin", "PHONE_SCREEN": "720x1280"}
                if value is not None:
                    env["OCEAN_PHONE_VNC_SECRETS"] = value
                result = subprocess.run(["bash", str(HERE / "entrypoint.sh")], env=env, capture_output=True,
                                        text=True, timeout=10, check=False)
                self.assertEqual(result.returncode, 1, value)
                self.assertIn("OCEAN_PHONE_VNC_SECRETS must name a path under /tmp", result.stderr)
                self.assertEqual(result.stdout, "")

    def test_refuses_without_tmpfs_and_waits_for_boot_before_ready(self):
        self.assertLess(self.entrypoint.index('$3 == "tmpfs"'), self.entrypoint.index("mktemp -d /tmp/phone-viewer"))
        ready = self.entrypoint.index('echo "phone-viewer: ready')
        for step in ("wait_for_boot\n", 'wait_for_rfb "${VNC_PORT}"', "wait_for_http \"http://127.0.0.1:${NOVNC_PORT}",
                     "require_children_running\n"):
            self.assertLess(self.entrypoint.rindex(step), ready, step)
        self.assertIn("sys.boot_completed", self.entrypoint)

    def test_entrypoint_is_valid_bash(self):
        result = subprocess.run(["bash", "-n", str(HERE / "entrypoint.sh")], capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
