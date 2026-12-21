"""Phones in the pool's HTTP service, with fakes: no Docker, no phone, no network beyond loopback.

Run from platform/ocean-os:
    python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'
"""

import http.client
import json
import sys
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import phone_service  # noqa: E402  (import after sys.path)
from test_phone_runtime import FakeDocker  # noqa: E402

pool = phone_service.pool
phone = phone_service.phone
gateway = __import__("gateway")

TOKEN = "pool-token-0123456789abcdef"
NOW = 1_800_000_000.0
PASSWORDS = ("Ctrl1234", "View5678")
PNG = b"\x89PNG\r\n\x1a\n" + b"fake"
SIZE = b"Physical size: 720x1280\n"


class FakeRunner:
    """Stands in for DockerExecRunner: records (viewer, plan) and answers per action."""

    def __init__(self):
        self.calls = []
        self.answers = {"screen_size": [SIZE], "screenshot": [PNG]}
        self.errors = []

    def run(self, target, plan):
        self.calls.append((target, plan))
        if self.errors:
            raise self.errors.pop(0)
        return self.answers.get(plan.action, [b""] * len(plan.steps))


class FakePhoneRuntime:
    """Stands in for PooledPhoneRuntime: in-memory phones, never runs docker."""

    def __init__(self):
        self.runner = FakeRunner()
        self.created, self.removed, self.dead = [], [], set()
        self.networks, self.volumes = set(), set()
        self.free_gb = 100.0
        self.leaks, self.probes = set(), []

    def create(self, session_id, headful, seed_profile=None, vnc_passwords=None):
        self.created.append((session_id, headful, seed_profile))
        self.networks.add(session_id)
        self.volumes.add(session_id)
        return phone_service.PooledPhone(session_id, f"phone-{session_id}", f"view-{session_id}",
                                         42000 + len(self.created), *vnc_passwords,
                                         screen={"width": 720, "height": 1280})

    def remove(self, container):
        self.removed.append(container.session_id)
        self.networks.discard(container.session_id)
        self.volumes.discard(container.session_id)

    def remove_network(self, session_id):
        self.networks.discard(session_id)

    def remove_volume(self, session_id):
        self.volumes.discard(session_id)

    def list_networks(self):
        return sorted(self.networks)

    def list_volumes(self):
        return sorted(self.volumes)

    def list_containers(self):
        return [phone_service.PooledPhone(s, f"phone-{s}", f"view-{s}", 42000, running=s not in self.dead)
                for (s, _, _) in self.created if s not in self.removed]

    def disk_free_gb(self):
        return self.free_gb

    def probe_isolation(self, probe_id, targets):
        self.probes.append(probe_id)
        return [t for t in targets if t in self.leaks], None

    def ensure_egress_rules(self):
        return False


class Refusals(unittest.TestCase):
    def assertPoolError(self, status, code, call):
        with self.assertRaises(pool.PoolError) as caught:
            call()
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))
        return caught.exception


class PooledRuntimeTests(Refusals):
    def setUp(self):
        self.docker = FakeDocker(self)
        self.runner = FakeRunner()
        self.sleeps = []
        self.runtime = phone_service.PooledPhoneRuntime(("docker",), runner=self.runner, sleep=self.sleeps.append)
        self.docker.answers[("run", "--detach")] = [("cid-phone\n", 0), ("cid-view\n", 0)]
        self.docker.answers[("port", "cid-phone", "6080/tcp")] = ("127.0.0.1:42000\n", 0)

    def test_create_uses_a_pool_range_network_waits_for_boot_and_reports_the_screen(self):
        self.runner.errors = [pool.PoolError(502, "action_failed", "phone screen_size exited 1")] * 2
        with patch.object(phone_service.secrets, "randbelow", return_value=7):
            container = self.runtime.create("s1", vnc_passwords=PASSWORDS)
        self.assertEqual(self.docker.calls[0][1:], [
            "network", "create", "--subnet", "10.213.7.0/24",
            "--opt", f"com.docker.network.bridge.name={pool.bridge_for('ocean-phone-net-s1')}",
            "--label", "agentsworld.job=ocean-phone-pool", "--label", "ocean.phone-pool.session=s1",
            "ocean-phone-net-s1"])
        self.assertTrue(pool.bridge_for("ocean-phone-net-s1").startswith("obp-"))
        self.assertEqual([tuple(c[1:3]) for c in self.docker.calls],
                         [("network", "create"), ("volume", "create"), ("run", "--detach"), ("run", "--detach"),
                          ("exec", "--interactive"), ("port", "cid-phone")])
        self.assertEqual(self.docker.calls[2][1:], self.runtime.phone_run_args("s1"))
        self.assertEqual(self.docker.inputs[4], "Ctrl1234\n__BEGIN_VIEWONLY__\nView5678\n")
        self.assertEqual((container.container_id, container.viewer_id, container.vnc_port),
                         ("cid-phone", "cid-view", 42000))
        self.assertEqual((container.screen, container.running), ({"width": 720, "height": 1280}, True))
        self.assertEqual(container.vnc_passwords, PASSWORDS)
        self.assertEqual([target for target, _ in self.runner.calls], ["cid-view"] * 3)
        self.assertEqual(self.sleeps, [phone_service.READY_POLL_SECONDS] * 2)
        for argv in self.docker.calls:
            self.assertFalse(any("5555" in arg and "publish" in arg for arg in argv), argv)
            self.assertFalse(any(secret in arg for secret in PASSWORDS for arg in argv), argv)

    def test_a_phone_that_never_boots_is_torn_down_and_reported(self):
        self.runtime.ready_seconds = 0
        self.runner.errors = [pool.PoolError(504, "action_timeout", "phone screen_size timed out")]
        self.assertPoolError(503, "phone_not_ready", lambda: self.runtime.create("s1", vnc_passwords=PASSWORDS))
        tail = [c[1:] for c in self.docker.calls[-4:]]
        self.assertEqual(tail, [["rm", "--force", "ocean-phone-view-s1"], ["rm", "--force", "ocean-phone-s1"],
                                ["network", "rm", "ocean-phone-net-s1"], ["volume", "rm", "ocean-phone-data-s1"]])

    def test_network_create_retries_other_subnets_then_gives_up(self):
        self.docker.answers[("network", "create")] = [("", 1), ("", 1), ("", 0)]
        self.assertEqual(self.runtime.create_network("s1"), "ocean-phone-net-s1")
        self.assertEqual(len(self.docker.calls), 3)
        self.docker.answers[("network", "create")] = ("", 1)
        self.assertPoolError(503, "runtime_unavailable", lambda: self.runtime.create_network("s2"))

    def test_seed_and_malformed_secrets_are_refused_before_docker(self):
        self.assertPoolError(400, "seed_unsupported", lambda: self.runtime.create("s1", seed_profile="/x"))
        with self.assertRaises(ValueError):
            self.runtime.create("s1", vnc_passwords=("same1234", "same1234"))
        self.assertEqual(self.docker.calls, [])

    def test_listing_marks_a_session_running_only_when_both_containers_run(self):
        self.docker.answers[("ps", "--all")] = (
            "p1\tup\tphone\trunning\t127.0.0.1:42001->6080/tcp\n"
            "v1\tup\tviewer\trunning\t\n"
            "p2\tviewer-died\tphone\trunning\t127.0.0.1:42002->6080/tcp\n"
            "v2\tviewer-died\tviewer\texited\t\n"
            "v3\tlone-viewer\tviewer\trunning\t\n"
            "garbage line\n", 0)
        records = {r.session_id: r for r in self.runtime.list_containers()}
        self.assertEqual({s: r.running for s, r in records.items()},
                         {"up": True, "viewer-died": False, "lone-viewer": False})
        self.assertEqual((records["up"].container_id, records["up"].viewer_id, records["up"].vnc_port),
                         ("p1", "v1", 42001))
        self.assertIn("{{.State}}", self.docker.calls[0][-1])

    def test_orphan_networks_and_volumes_are_found_by_the_phone_labels(self):
        self.docker.answers[("network", "ls")] = ("ocean-phone-net-a\ta\nother-net\tb\n", 0)
        self.docker.answers[("volume", "ls")] = ("ocean-phone-data-c\tc\n", 0)
        self.assertEqual(self.runtime.list_networks(), ["a"])
        self.assertEqual(self.runtime.list_volumes(), ["c"])
        self.assertIn("label=ocean.phone-pool.session", self.docker.calls[0])
        self.docker.calls.clear()
        self.docker.answers[("network", "ls")] = ("", 0)
        self.docker.answers[("volume", "ls")] = [("", 0), ("ocean-phone-data-c\n", 0)]
        self.runtime.remove_network("a")
        self.runtime.remove_volume("c")
        self.assertEqual(self.docker.calls[0][1:], ["network", "rm", "ocean-phone-net-a"])
        self.assertEqual(self.docker.calls[2][1:], ["volume", "rm", "ocean-phone-data-c"])
        self.assertPoolError(503, "runtime_unavailable", lambda: self.runtime.remove_volume("c"))

    def test_disk_and_isolation_probes_run_the_viewer_image_never_android(self):
        self.assertIn(phone.VIEWER_IMAGE, self.runtime.disk_free_args())
        self.assertNotIn(phone.PHONE_IMAGE, self.runtime.disk_free_args())
        self.docker.answers[("run", "--rm")] = ("OPEN 192.168.5.2:9\nOPEN 9.9.9.9:9\nnoise\nEGRESS ok\n", 0)
        self.assertEqual(self.runtime.probe_isolation("probe-1", ["192.168.5.2:9", "10.0.0.1:1"]),
                         (["192.168.5.2:9"], None))
        run = self.docker.calls[1]
        create = self.docker.calls[0]
        gateway = create[create.index("--subnet") + 1].replace(".0/24", ".1")
        self.assertEqual(run[-4:], [pool.EGRESS_CHECK_TARGET, "192.168.5.2:9", "10.0.0.1:1", f"{gateway}:22"],
                         "the probe also checks the internet and the VM's sshd")
        # A phone VM with no internet does not pass as isolated.
        self.docker.answers[("run", "--rm")] = ("EGRESS timed out\n", 0)
        self.assertEqual(self.runtime.probe_isolation("probe-2", []), ([], "timed out"))
        self.docker.calls[:] = self.docker.calls[:3]
        self.assertIn(phone.VIEWER_IMAGE, run)
        self.assertNotIn(phone.PHONE_IMAGE, run)
        self.assertNotIn("--privileged", run)
        self.assertEqual(run[run.index("--network") + 1], "ocean-phone-net-probe-1")
        self.assertEqual(self.docker.calls[-1][1:], ["network", "rm", "ocean-phone-net-probe-1"])


class ServiceTests(Refusals):
    def setUp(self):
        self.now = NOW
        self.runtime = FakePhoneRuntime()
        self.runner = self.runtime.runner
        self.phones = phone_service.PhonePoolService(self.runtime, TOKEN, clock=lambda: self.now)

    def test_lease_document_is_the_phone_contract_and_names_no_adb(self):
        lease = self.phones.acquire("s1")
        self.assertEqual(self.runtime.created, [("s1", True, None)])
        document = self.phones.session_document(lease, "127.0.0.1")
        self.assertEqual(document["kind"], "phone")
        self.assertEqual(document["screen"], {"width": 720, "height": 1280, "dpi": 320})
        self.assertEqual(document["actions_url"], "/sessions/s1/phone")
        self.assertTrue(document["vnc_view_url"].startswith("http://127.0.0.1:42001/vnc.html#"))
        self.phones.gateway_port = 8766
        document = self.phones.session_document(lease, "127.0.0.1")
        self.assertTrue(document["vnc_url"].startswith(f"http://127.0.0.1:8766/p/s1/{lease.vnc_cap}/vnc/vnc.html#"))
        text = json.dumps(document)
        self.assertNotIn("5555", text)
        self.assertNotIn("adb", text.replace("adbkeyboard", ""))
        listed = self.phones.list_sessions("127.0.0.1")["sessions"]
        self.assertEqual([(s["kind"], s["session_id"]) for s in listed], [("phone", "s1")])
        self.assertEqual(self.phones.summary(), {"status": "ok", "sessions": 1, "max_sessions": 4})

    def test_cap_disk_floor_seed_and_expiry_apply_to_phones(self):
        self.assertPoolError(400, "seed_unsupported", lambda: self.phones.acquire("s0", "/seeds/x"))
        for n in range(4):
            self.phones.acquire(f"s{n}")
        self.assertPoolError(429, "capacity_reached", lambda: self.phones.acquire("s9"))
        self.phones.release("s0")
        self.runtime.free_gb = 5.0
        self.assertPoolError(507, "low_disk", lambda: self.phones.acquire("s9"))
        self.now += self.phones.ttl_seconds
        self.assertEqual(self.phones.expire_idle(), 3)
        self.assertEqual(sorted(self.runtime.removed), ["s0", "s1", "s2", "s3"])

    def test_reconcile_reaps_a_dead_phone_and_orphaned_resources(self):
        self.phones.acquire("s1")
        self.phones.acquire("s2")
        self.runtime.dead.add("s1")
        self.runtime.networks.add("ghost")
        self.runtime.volumes.add("ghost")
        self.assertEqual(self.phones.reconcile(), 1)
        self.assertIsNone(self.phones.lease("s1"))
        self.assertIsNotNone(self.phones.lease("s2"))
        self.assertEqual((self.runtime.networks, self.runtime.volumes), ({"s2"}, {"s2"}))

    def waiting_action(self, session_id="s1"):
        """Start a tap that has to wait for the phone; returns ``(thread, outcome)``."""
        outcome = []

        def act():
            try:
                outcome.append(self.phones.phone_action(session_id, "tap", {"x": 1, "y": 1}))
            except pool.PoolError as exc:
                outcome.append((exc.status, exc.code))

        waiter = threading.Thread(target=act)
        waiter.start()
        waiter.join(0.2)
        return waiter, outcome

    def test_one_action_at_a_time_per_phone(self):
        self.phones.acquire("s1")
        self.phones.acquire("s2")
        inside, release, order = threading.Event(), threading.Event(), []
        real_run = self.runner.run

        def slow(target, plan):
            order.append(("start", target, plan.action))
            if plan.action == "screenshot":
                inside.set()
                release.wait(5)
            order.append(("end", target, plan.action))
            return real_run(target, plan)

        self.runner.run = slow
        first = threading.Thread(target=self.phones.phone_action, args=("s1", "screenshot"))
        first.start()
        self.assertTrue(inside.wait(5))
        second, outcome = self.waiting_action()
        self.assertTrue(second.is_alive(), "the second action waits for the first")
        self.assertEqual(outcome, [])
        # Another phone is not held up.
        self.assertIsNone(self.phones.phone_action("s2", "tap", {"x": 1, "y": 1}))
        release.set()
        first.join(5)
        second.join(5)
        self.assertEqual(outcome, [None])
        self.assertEqual([step for step in order if step[1] == "view-s1"],
                         [("start", "view-s1", "screenshot"), ("end", "view-s1", "screenshot"),
                          ("start", "view-s1", "tap"), ("end", "view-s1", "tap")])

    def test_an_action_stops_when_its_phone_lease_ends_while_it_waits(self):
        self.phones.acquire("s1")
        lease = self.phones.lease("s1")
        with lease.actions:
            waiter, outcome = self.waiting_action()
            self.phones.release("s1")
        waiter.join(5)
        self.assertEqual(outcome, [(404, "not_found")])
        self.assertEqual(self.runner.calls, [], "nothing ran on the released phone")

    def test_an_action_that_waited_is_refused_when_the_pool_started_draining(self):
        self.phones.acquire("s1")
        lease = self.phones.lease("s1")
        with lease.actions:
            waiter, outcome = self.waiting_action()
            with self.phones._lock:
                self.phones._draining = True
        waiter.join(5)
        self.assertEqual(outcome, [(503, "draining")])
        self.assertEqual(self.runner.calls, [])

    def test_health_summary_never_calls_the_phone_runtime(self):
        self.phones.acquire("s1")
        with patch.object(self.runtime, "disk_free_gb", side_effect=AssertionError("runtime called")):
            self.assertEqual(self.phones.summary(), {"status": "ok", "sessions": 1, "max_sessions": 4})
        self.phones.configure_isolation(["192.168.5.2:1"])
        self.assertEqual(self.phones.summary()["status"], "isolation_failed")

    def test_actions_run_in_the_viewer_against_the_reported_screen(self):
        self.phones.acquire("s1")
        self.assertIsNone(self.phones.phone_action("s1", "tap", {"x": 719, "y": 1279}))
        target, plan = self.runner.calls[-1]
        self.assertEqual(target, "view-s1")
        self.assertEqual(plan.steps, (("adb", "-s", "127.0.0.1:5555", "shell", "input", "tap", "719", "1279"),))
        self.assertEqual(self.phones.phone_action("s1", "screenshot"), PNG)
        self.assertEqual(self.phones.phone_action("s1", "screen_size"), {"width": 720, "height": 1280})
        ran = len(self.runner.calls)
        self.assertPoolError(400, "invalid_action", lambda: self.phones.phone_action("s1", "tap", {"x": 720, "y": 0}))
        self.assertPoolError(400, "invalid_action", lambda: self.phones.phone_action("s1", "shell", {"cmd": "id"}))
        self.assertPoolError(400, "invalid_action",
                             lambda: self.phones.phone_action("s1", "tap", {"x": "1; reboot", "y": 1}))
        self.assertPoolError(503, "apk_root_unset",
                             lambda: self.phones.phone_action("s1", "install_apk", {"path": "/x.apk"}))
        self.assertPoolError(404, "not_found", lambda: self.phones.phone_action("ghost", "screenshot"))
        self.assertEqual(len(self.runner.calls), ran, "refused requests never reach the phone")

    def test_text_reaches_the_device_shell_quoted(self):
        self.phones.acquire("s1")
        self.phones.phone_action("s1", "type", {"text": "a b'c;reboot"})
        _, plan = self.runner.calls[-1]
        self.assertEqual(plan.steps[0][:6], ("adb", "-s", "127.0.0.1:5555", "shell", "input", "text"))
        self.assertEqual(plan.steps[0][6], "'a%sb'\"'\"'c;reboot'")

    def test_actions_and_leases_are_refused_while_phone_isolation_is_failing(self):
        self.phones.acquire("s1")
        self.phones.configure_isolation(["192.168.5.2:1"])
        self.runtime.leaks = {"192.168.5.2:1"}
        self.phones.check_isolation()
        self.assertPoolError(503, "isolation_failed", lambda: self.phones.phone_action("s1", "screenshot"))
        self.assertPoolError(503, "isolation_failed", lambda: self.phones.acquire("s2"))
        self.assertEqual(self.phones.summary()["status"], "isolation_failed")
        self.runtime.leaks = set()
        self.phones.check_isolation_if_due()
        self.assertEqual(self.phones.phone_action("s1", "screenshot"), PNG)

    def test_runner_failures_pass_through_and_unknown_ones_fail_closed(self):
        self.phones.acquire("s1")
        self.runner.errors = [pool.PoolError(504, "action_timeout", "phone tap timed out"), RuntimeError("boom")]
        self.assertPoolError(504, "action_timeout", lambda: self.phones.phone_action("s1", "tap", {"x": 1, "y": 1}))
        self.assertPoolError(503, "runtime_unavailable",
                             lambda: self.phones.phone_action("s1", "tap", {"x": 1, "y": 1}))


class HTTPTests(unittest.TestCase):
    def setUp(self):
        from test_pool_service import FakeRuntime
        self.desktops_runtime = FakeRuntime()
        self.desktops = pool.PoolService(self.desktops_runtime, TOKEN, HERE, clock=lambda: NOW)
        self.runtime = FakePhoneRuntime()
        self.phones = phone_service.PhonePoolService(self.runtime, TOKEN, clock=lambda: NOW)
        self.server = self.serve(self.phones)

    def serve(self, phones):
        server = pool.PoolHTTPServer(("127.0.0.1", 0), self.desktops, log_requests=False, phone_service=phones)
        threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server

    def call(self, method, path, body=None, token=TOKEN, server=None):
        connection = http.client.HTTPConnection("127.0.0.1", (server or self.server).server_address[1], timeout=10)
        self.addCleanup(connection.close)
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        payload = None if body is None else json.dumps(body).encode("utf-8")
        connection.request(method, path, body=payload, headers=headers)
        response = connection.getresponse()
        raw = response.read()
        if response.getheader("Content-Type") == "application/json":
            return response, json.loads(raw)
        return response, raw

    def test_one_session_holds_a_desktop_and_a_phone_and_kind_picks_between_them(self):
        response, desktop = self.call("POST", "/sessions", {"session_id": "s1"})
        self.assertEqual(response.status, 201)
        self.assertEqual(sorted(desktop), ["cdp_ws_url", "expires_at", "vnc_url", "vnc_view_url"])
        response, same = self.call("POST", "/sessions", {"session_id": "s2", "kind": "desktop"})
        self.assertEqual(sorted(same), sorted(desktop))
        response, phone_doc = self.call("POST", "/sessions", {"session_id": "s1", "kind": "phone"})
        self.assertEqual((response.status, phone_doc["kind"], phone_doc["session_id"]), (201, "phone", "s1"))
        self.assertNotIn("cdp_ws_url", phone_doc)

        response, listed = self.call("GET", "/sessions")
        self.assertEqual([(s["kind"], s["session_id"]) for s in listed["sessions"]],
                         [("desktop", "s1"), ("desktop", "s2"), ("phone", "s1")])
        response, health = self.call("GET", "/health")
        self.assertEqual((health["sessions"], health["phone"]),
                         (2, {"status": "ok", "sessions": 1, "max_sessions": 4}))

        response, renewed = self.call("POST", "/sessions/s1/renew?kind=phone")
        self.assertEqual((response.status, renewed["kind"]), (200, "phone"))
        response, renewed = self.call("POST", "/sessions/s1/renew")
        self.assertIn("cdp_ws_url", renewed)
        self.assertEqual(self.call("POST", "/sessions/s2/renew?kind=phone")[0].status, 404)

        self.assertEqual(self.call("DELETE", "/sessions/s1?kind=phone")[0].status, 200)
        self.assertIsNone(self.phones.lease("s1"))
        self.assertIsNotNone(self.desktops.lease("s1"), "the desktop of the same session is untouched")
        self.assertEqual(self.call("DELETE", "/sessions/s1?kind=desktop")[0].status, 200)
        self.assertIsNone(self.desktops.lease("s1"))

    def test_bad_kinds_seeds_and_tokens(self):
        for path, method, body in [("/sessions", "POST", {"session_id": "s1", "kind": "tablet"}),
                                   ("/sessions", "POST", {"session_id": "s1", "kind": 5}),
                                   ("/sessions/s1?kind=tablet", "DELETE", None),
                                   ("/sessions/s1/renew?kind=phone&kind=desktop", "POST", None)]:
            response, reply = self.call(method, path, body)
            self.assertEqual((response.status, reply["error"]), (400, "invalid_kind"), path)
        response, reply = self.call("POST", "/sessions", {"session_id": "s1", "kind": "phone", "seed_profile": "/x"})
        self.assertEqual((response.status, reply["error"]), (400, "seed_unsupported"))
        for method, path, body in [("POST", "/sessions", {"session_id": "s1", "kind": "phone"}),
                                   ("POST", "/sessions/s1/phone", {"action": "screenshot"}),
                                   ("DELETE", "/sessions/s1?kind=phone", None)]:
            self.assertEqual(self.call(method, path, body, token="wrong-token-0123456789")[0].status, 401)
            self.assertEqual(self.call(method, path, body, token=None)[0].status, 401)
        self.assertEqual(self.runtime.created, [])

    def test_phone_actions_over_http(self):
        self.call("POST", "/sessions", {"session_id": "s1", "kind": "phone"})
        self.call("POST", "/sessions", {"session_id": "s2"})
        response, reply = self.call("POST", "/sessions/s1/phone", {"action": "tap", "x": 10, "y": 20})
        self.assertEqual((response.status, reply), (200, {"result": None}))
        response, raw = self.call("POST", "/sessions/s1/phone", {"action": "screenshot"})
        self.assertEqual((response.status, response.getheader("Content-Type"), raw), (200, "image/png", PNG))
        response, reply = self.call("POST", "/sessions/s1/phone", {"action": "screen_size"})
        self.assertEqual(reply, {"result": {"width": 720, "height": 1280}})
        for body, status, code in [({"action": "tap", "x": True, "y": 1}, 400, "invalid_action"),
                                   ({"action": "reboot"}, 400, "invalid_action"),
                                   ({}, 400, "invalid_action")]:
            response, reply = self.call("POST", "/sessions/s1/phone", body)
            self.assertEqual((response.status, reply["error"]), (status, code), body)
        response, reply = self.call("POST", "/sessions/s2/phone", {"action": "screenshot"})
        self.assertEqual((response.status, reply["error"]), (404, "not_found"), "a desktop-only session has no phone")
        response, _ = self.call("GET", "/sessions/s1/phone")
        self.assertEqual((response.status, response.getheader("Allow")), (405, "POST"))

    def test_without_a_phone_runtime_phones_are_refused_clearly_and_desktops_still_work(self):
        server = self.serve(None)
        for method, path, body in [("POST", "/sessions", {"session_id": "s1", "kind": "phone"}),
                                   ("POST", "/sessions/s1/phone", {"action": "screenshot"}),
                                   ("POST", "/sessions/s1/renew?kind=phone", None),
                                   ("DELETE", "/sessions/s1?kind=phone", None)]:
            response, reply = self.call(method, path, body, server=server)
            self.assertEqual((response.status, reply["error"]), (503, "phone_unavailable"), path)
        self.assertEqual(self.call("POST", "/sessions", {"session_id": "s1"}, server=server)[0].status, 201)
        self.assertIsNone(self.call("GET", "/health", server=server)[1]["phone"])


class GatewayTests(unittest.TestCase):
    def setUp(self):
        from test_pool_service import FakeRuntime
        self.desktops = pool.PoolService(FakeRuntime(), TOKEN, HERE, clock=lambda: NOW)
        self.phones = phone_service.PhonePoolService(FakePhoneRuntime(), TOKEN, clock=lambda: NOW)
        self.gateway = gateway.GatewayServer(("127.0.0.1", 0), self.desktops)
        self.addCleanup(self.gateway.server_close)
        self.desk = self.desktops.acquire("s1")
        self.phone = self.phones.acquire("s1")

    def refused(self, *args):
        with self.assertRaises(gateway.Reject) as caught:
            self.gateway.authorize(*args)
        return caught.exception.status == 404

    def test_phone_links_need_a_phone_service_and_the_phones_own_capability(self):
        self.assertTrue(self.refused("s1", self.phone.vnc_cap, "vnc", True), "no phone service yet")
        self.gateway.phone_service = self.phones
        self.assertIs(self.gateway.authorize("s1", self.phone.vnc_cap, "vnc", True), self.phone)
        self.assertIs(self.gateway.authorize("s1", self.desk.vnc_cap, "vnc"), self.desk)
        self.assertTrue(self.refused("s1", self.desk.vnc_cap, "vnc", True), "a desktop key opens no phone")
        self.assertTrue(self.refused("s1", self.phone.vnc_cap, "vnc"), "a phone key opens no desktop")
        self.assertTrue(self.refused("s1", self.phone.cdp_cap, "cdp", True), "a phone has no CDP")
        self.phones.release("s1")
        self.assertTrue(self.refused("s1", self.phone.vnc_cap, "vnc", True), "released")

    def test_split_target_by_prefix(self):
        self.assertEqual(gateway.split_target("/p/s1/cap/vnc/vnc.html", "p"), ("s1", "cap", "vnc", "/vnc.html"))
        for target, prefix in [("/p/s1/cap/vnc/x", "b"), ("/b/s1/cap/vnc/x", "p"), ("/x/s1/cap/vnc/x", "p")]:
            with self.assertRaises(gateway.Reject):
                gateway.split_target(target, prefix)


class ServeTests(unittest.TestCase):
    """The real ``serve`` loop with a phone service next to the desktop one."""

    def test_phones_are_swept_while_serving_and_drained_at_shutdown(self):
        import os
        import signal
        import time
        from test_pool_service import FakeRuntime

        now = [NOW]
        desktops = pool.PoolService(FakeRuntime(), TOKEN, HERE, clock=lambda: now[0])
        runtime = FakePhoneRuntime()
        phones = phone_service.PhonePoolService(runtime, TOKEN, clock=lambda: now[0])
        phones.acquire("idle")
        now[0] += phones.ttl_seconds - 1
        phones.acquire("live")
        phones.configure_isolation(["192.168.5.2:1"])
        now[0] += 2  # "idle" is past its lease, "live" is not
        server = pool.PoolHTTPServer(("127.0.0.1", 0), desktops, log_requests=False, phone_service=phones)
        seen = {}

        def stop_once_swept():
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if runtime.removed == ["idle"] and runtime.probes:
                    break
                time.sleep(0.02)
            # What the sweep did, read before the drain removes the rest.
            seen.update(removed=list(runtime.removed), probes=len(runtime.probes),
                        isolation=phones.summary()["status"], live=phones.lease("live") is not None)
            os.kill(os.getpid(), signal.SIGTERM)

        threading.Thread(target=stop_once_swept, daemon=True).start()
        with patch.object(pool, "_log"):
            self.assertEqual(pool.serve(server, sweep_seconds=0.05), 0)
        self.assertEqual(seen["removed"], ["idle"], "the sweep expired the idle phone and only that one")
        self.assertTrue(seen["live"])
        self.assertGreaterEqual(seen["probes"], 1, "the sweep re-checked phone isolation")
        self.assertEqual(seen["isolation"], "ok")
        self.assertEqual(runtime.removed, ["idle", "live"], "shutdown drained the remaining phone")
        self.assertEqual((runtime.networks, runtime.volumes), (set(), set()))
        self.assertEqual(phones.summary()["status"], "draining")
        self.assertEqual(desktops.health()["status"], "draining")


class EntryPointTests(unittest.TestCase):
    def run_main(self, argv):
        from test_pool_service import FakeRuntime
        captured = {}

        def fake_serve(server, sweep_seconds=60, gateway=None):
            captured.update(server=server, gateway=gateway)
            return 0

        def fake_build(docker, token, **kwargs):
            captured.update(docker=docker, kwargs=kwargs)
            return phone_service.PhonePoolService(self.phone_runtime, token)

        self.phone_runtime = FakePhoneRuntime()
        with patch.object(pool, "DockerRuntime", return_value=FakeRuntime()), \
                patch.object(pool, "serve", fake_serve), patch.object(pool, "_log", lambda message: None), \
                patch.object(pool, "primary_ipv4", return_value=None), \
                patch.object(phone_service, "build", fake_build):
            status = pool.main(["--port", "0", "--gateway-port", "0", "--token", TOKEN, *argv])
        for name in ("gateway", "server"):
            if captured.get(name) is not None:
                if name == "gateway":
                    captured[name].shutdown()
                captured[name].server_close()
        return status, captured

    def test_phone_docker_flag_builds_reconciles_and_isolates_the_phone_service(self):
        status, seen = self.run_main(["--phone-docker", "docker --context colima-ocean-phones",
                                      "--phone-max-sessions", "2", "--phone-apk-root", "/apks",
                                      "--phone-egress-fix-command", "fix --now"])
        self.assertEqual(status, 0)
        self.assertEqual(seen["docker"], ["docker", "--context", "colima-ocean-phones"])
        self.assertEqual(seen["kwargs"], {"apk_root": "/apks", "egress_fix_command": ["fix", "--now"],
                                          "ttl_seconds": pool.DEFAULT_TTL_SECONDS, "max_sessions": 2})
        phones = seen["server"].phone_service
        self.assertIs(seen["gateway"].phone_service, phones)
        self.assertEqual(phones.gateway_port, seen["server"].service.gateway_port)
        self.assertEqual(phones.health()["isolation"], "ok")
        self.assertEqual(len(self.phone_runtime.probes), 1, "the phone runtime gets its own isolation probe")

    def test_without_the_flag_there_is_no_phone_service(self):
        status, seen = self.run_main([])
        self.assertEqual(status, 0)
        self.assertIsNone(seen["server"].phone_service)
        self.assertNotIn("docker", seen)

    def test_an_unreachable_phone_runtime_does_not_stop_the_desktop_pool(self):
        with patch.object(FakePhoneRuntime, "list_containers", side_effect=pool.RuntimeUnavailable("down")):
            status, seen = self.run_main(["--phone-docker", "docker"])
        self.assertEqual(status, 0)
        self.assertIsNotNone(seen["server"].phone_service)


class BuildTests(unittest.TestCase):
    def test_build_wires_the_phone_context_runner_and_limits(self):
        phones = phone_service.build(["docker", "--context", "phones"], TOKEN, apk_root=str(HERE),
                                     egress_fix_command=["fix"], max_sessions=2)
        runtime = phones._runtime
        self.assertEqual(runtime.command, ("docker", "--context", "phones"))
        self.assertEqual(runtime.runner.command, ("docker", "--context", "phones"))
        self.assertEqual(runtime.egress_fix_command, ("fix",))
        self.assertIs(phones._runner, runtime.runner)
        self.assertEqual((phones.max_sessions, phones.min_free_gb), (2, phone_service.DEFAULT_MIN_FREE_GB))
        self.assertEqual(phones._apk_root, HERE)


if __name__ == "__main__":
    unittest.main()
