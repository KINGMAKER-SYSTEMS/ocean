"""Phone-pool checks without Docker: the exact docker argv, teardown, action
quoting, a lease round trip through the unchanged PoolService, and static
contract checks on the viewer image.

Run from platform/ocean-os:
    python3 -B -m unittest discover -s ops/phone-pool -p test_phone_runtime.py
"""

from pathlib import Path
import shlex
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
CONTAINER = phone.PhoneContainer("s1", "cid-phone", "cid-view", 41000, 42000)


class FakeDocker:
    """Captures every docker argv; answers from a table keyed by the first two args (a list answers in turn)."""

    def __init__(self, test):
        self.calls = []
        self.answers = {}
        self.binary_calls = []
        patcher = patch.object(subprocess, "run", side_effect=self._run)
        patcher.start()
        test.addCleanup(patcher.stop)

    def _run(self, command, **kwargs):
        self.calls.append(command)
        if "encoding" not in kwargs:
            self.binary_calls.append(command)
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
                "--publish", "127.0.0.1::5555",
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
                "--restart", "on-failure:5",
                "--cap-drop", "ALL",
                "--security-opt", "no-new-privileges",
                "--memory", "512m",
                "--cpus", "0.5",
                "--tmpfs", "/tmp",
                "--env", "PHONE_SERIAL=127.0.0.1:5555",
                "--env", "PHONE_SCREEN=720x1280",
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
        self.docker.answers[("port", "cid-phone", "5555/tcp")] = ("127.0.0.1:41000\n", 0)
        self.docker.answers[("port", "cid-phone", "6080/tcp")] = ("127.0.0.1:42000\n", 0)

    def test_create_order_and_ports(self):
        container = self.runtime.create("s1")
        self.assertEqual(container, CONTAINER)
        verbs = [tuple(c[1:3]) for c in self.docker.calls]
        self.assertEqual(
            verbs,
            [("network", "create"), ("volume", "create"), ("run", "--detach"), ("run", "--detach"),
             ("port", "cid-phone"), ("port", "cid-phone")],
        )
        self.assertEqual(self.docker.calls[2][1:], self.runtime.phone_run_args("s1"))
        self.assertEqual(self.docker.calls[3][1:], self.runtime.viewer_run_args("s1"))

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
        self.assertEqual(records["s1"], CONTAINER)
        self.assertEqual(records["s2"], phone.PhoneContainer("s2", "", "cid-lone", 0, 0))
        self.assertIn("label=agentsworld.job=ocean-phone-pool", self.docker.calls[0])

    def test_orphan_viewer_removal_skips_the_missing_phone(self):
        self.runtime.remove(phone.PhoneContainer("s2", "", "cid-lone", 0, 0))
        self.assertEqual(self.docker.calls[0][1:], ["rm", "--force", "cid-lone"])
        self.assertEqual(self.docker.calls[1][1:3], ["network", "rm"])


class ActionTests(unittest.TestCase):
    def setUp(self):
        self.runtime = phone.PhoneRuntime()
        self.adb = ["exec", "cid-view", "adb", "-s", "127.0.0.1:5555"]

    def argv(self, action, **params):
        return self.runtime.action_argv(CONTAINER, action, params)

    def assertRefused(self, action, **params):
        with self.assertRaises(pool.PoolError) as caught:
            self.argv(action, **params)
        self.assertEqual((caught.exception.status, caught.exception.code), (400, "invalid_action"))

    def test_tap_swipe_key_screenshot_ui_tree(self):
        self.assertEqual(self.argv("tap", x=10, y=20), self.adb + ["shell", "input", "tap", "10", "20"])
        self.assertEqual(
            self.argv("swipe", x1=1, y1=2, x2=3, y2=4, duration_ms=300),
            self.adb + ["shell", "input", "swipe", "1", "2", "3", "4", "300"],
        )
        self.assertEqual(self.argv("key", key="back"), self.adb + ["shell", "input", "keyevent", "KEYCODE_BACK"])
        self.assertEqual(self.argv("screenshot"), self.adb + ["exec-out", "screencap", "-p"])
        self.assertEqual(self.argv("ui_tree"), self.adb + ["exec-out", "uiautomator", "dump", "/dev/tty"])

    def test_numbers_must_be_in_range_integers(self):
        for bad in (-1, 10_001, 1.5, "5", True, None):
            self.assertRefused("tap", x=bad, y=1)
        self.assertRefused("swipe", x1=1, y1=2, x2=3, y2=4, duration_ms=10_001)

    def test_type_is_one_quoted_word_for_the_device_shell(self):
        argv = self.argv("type", text="a b'c;reboot $(id)")
        self.assertEqual(argv[:-1], self.adb + ["shell", "input", "text"])
        # The device shell must see exactly one word that decodes back to the input.
        self.assertEqual(shlex.split(argv[-1]), ["a%sb'c;reboot%s$(id)"])

    def test_type_refuses_non_ascii_control_empty_and_long_text(self):
        for bad in ("", "é", "line\nbreak", "tab\t", "x" * 501, 5, None):
            self.assertRefused("type", text=bad)

    def test_open_url_accepts_http_and_quotes(self):
        argv = self.argv("open_url", url="https://example.com/a?b=1&c='x'")
        self.assertEqual(argv[:-1], self.adb + ["shell", "am", "start", "-a", "android.intent.action.VIEW", "-d"])
        self.assertEqual(shlex.split(argv[-1]), ["https://example.com/a?b=1&c='x'"])

    def test_open_url_refuses_other_schemes_and_spaces(self):
        for bad in ("javascript:alert(1)", "intent://x#Intent;end", "file:///data", "content://x",
                    "https://a b", "", "https://é", None):
            self.assertRefused("open_url", url=bad)

    def test_unknown_key_action_and_params(self):
        self.assertRefused("key", key="KEYCODE_HOME")
        self.assertRefused("reboot")
        with self.assertRaises(pool.PoolError):
            self.runtime.action_argv(CONTAINER, "tap", ["x", 1])

    def test_act_runs_binary_and_refuses_empty_screenshot(self):
        docker = FakeDocker(self)
        docker.answers[("exec", "cid-view")] = (b"\x89PNG", 0)
        self.assertEqual(self.runtime.act(CONTAINER, "screenshot"), b"\x89PNG")
        self.assertEqual(docker.binary_calls, [["docker", *self.adb, "exec-out", "screencap", "-p"]])
        docker.answers[("exec", "cid-view")] = (b"", 0)
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.act(CONTAINER, "screenshot")
        docker.answers[("exec", "cid-view")] = (b"", 1)
        with self.assertRaises(pool.RuntimeUnavailable):
            self.runtime.act(CONTAINER, "tap", {"x": 1, "y": 1})


class PoolRoundTripTests(unittest.TestCase):
    def test_unchanged_pool_service_leases_and_releases_a_phone(self):
        docker = FakeDocker(self)
        docker.answers[("run", "--detach")] = [("cid-phone\n", 0), ("cid-view\n", 0)]
        docker.answers[("port", "cid-phone", "5555/tcp")] = ("127.0.0.1:41000\n", 0)
        docker.answers[("port", "cid-phone", "6080/tcp")] = ("127.0.0.1:42000\n", 0)
        docker.answers[("info", "--format")] = ("/var/lib/docker\n", 0)
        with tempfile.TemporaryDirectory() as seeds:
            service = phone.phone_pool(token=TOKEN, seed_root=seeds)
            self.assertEqual(service.max_sessions, 4)
            with patch.object(pool.shutil, "disk_usage", return_value=type("U", (), {"free": 100 * pool.BYTES_PER_GB})()):
                lease = service.acquire("s1")
                self.assertEqual((lease.container.adb_port, lease.container.vnc_port), (41000, 42000))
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

    def test_view_only_is_enforced_by_x11vnc_and_vnc_stays_on_loopback(self):
        self.assertIn("__BEGIN_VIEWONLY__", self.entrypoint)
        self.assertIn('-passwdfile "${VNC_PASSFILE}"', self.entrypoint)
        self.assertIn('-localhost -rfbport "${VNC_PORT}"', self.entrypoint)
        self.assertIn('"${control_secret:0:8}" == "${view_secret:0:8}"', self.entrypoint)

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
