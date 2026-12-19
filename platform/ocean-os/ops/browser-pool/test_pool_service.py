import http.client
import json
import os
import tempfile
import threading
import unittest
import urllib.error
import urllib.request

from pool_service import (
    CPU_LIMIT,
    DEFAULT_MAX_SESSIONS,
    DEFAULT_TTL_SECONDS,
    JOB_LABEL,
    MAX_BODY_BYTES,
    MEMORY_LIMIT,
    MIN_TOKEN_LENGTH,
    PROFILE_ENV,
    SESSION_LABEL,
    Container,
    DockerRuntime,
    PoolError,
    PoolHTTPServer,
    PoolService,
    RuntimeUnavailable,
    format_utc,
    require_token,
    volume_for,
)

TOKEN = "test-token-0123456789abcdef"
T0 = 1_800_000_000.0  # 2027-01-15T08:26:40Z


class FakeRuntime:
    """Same interface as DockerRuntime, with containers kept in memory."""

    def __init__(self, disk_free_gb=100.0):
        self.free_gb = disk_free_gb
        self.creates = []
        self.removed = []
        self.orphans = []
        self.failing = None  # operation whose call fails: create/remove/volume/list/disk
        self.gate = None  # (entered, release): create blocks until released

    def _check(self, operation):
        if self.failing == operation:
            raise RuntimeUnavailable(f"fake {operation} failed")

    def create(self, session_id, headful, seed_profile):
        self._check("create")
        serial = len(self.creates) + 1
        self.creates.append(
            {"session_id": session_id, "headful": headful, "seed_profile": seed_profile}
        )
        if self.gate:
            self.gate[0].set()
            self.gate[1].wait(5)
        return Container(
            session_id,
            f"{serial:064x}",
            volume_for(session_id),
            f"ws://127.0.0.1:{9000 + serial}/devtools/browser/fake",
            f"http://127.0.0.1:{7000 + serial}/vnc.html",
        )

    def remove(self, container):
        self._check("remove")
        self.removed.append(container)
        self._check("volume")  # the container went, its volume survived

    def list_containers(self):
        self._check("list")
        return list(self.orphans)

    def disk_free_gb(self):
        self._check("disk")
        return self.free_gb


class PoolServiceTests(unittest.TestCase):
    def setUp(self):
        self.now = T0
        self.runtime = FakeRuntime()
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.seed_root = os.path.realpath(directory.name)
        self.seed = os.path.join(self.seed_root, "profile")
        os.mkdir(self.seed)
        self.service = PoolService(
            self.runtime, TOKEN, max_sessions=2, ttl_seconds=1800, min_free_gb=30,
            seed_root=self.seed_root, clock=lambda: self.now,
        )

    def assertRefused(self, status, code, call):
        with self.assertRaises(PoolError) as caught:
            call()
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))

    def test_create_returns_endpoints_and_copies_seed(self):
        lease = self.service.acquire("job-1", seed_profile=self.seed, headful=True)
        self.assertEqual(lease["session_id"], "job-1")
        self.assertTrue(lease["cdp_ws_url"].startswith("ws://127.0.0.1:"))
        self.assertTrue(lease["vnc_url"].startswith("http://127.0.0.1:"))
        self.assertEqual(lease["expires_at"], "2027-01-15T08:30:00Z")
        self.assertEqual(lease["ttl_seconds"], 1800)
        # The seed is handed to the runtime as a directory to copy, never mounted.
        self.assertEqual(self.runtime.creates, [
            {"session_id": "job-1", "headful": True, "seed_profile": self.seed}
        ])
        self.assertEqual(self.service.health()["sessions"], 1)

    def test_seed_profiles_are_confined_to_the_seed_root(self):
        outside = tempfile.TemporaryDirectory()
        self.addCleanup(outside.cleanup)
        os.symlink(outside.name, os.path.join(self.seed_root, "escape"))
        for seed in (outside.name, "../etc", "escape"):
            self.assertRefused(403, "seed_profile_forbidden",
                               lambda seed=seed: self.service.acquire("job-1", seed_profile=seed))
        self.assertRefused(400, "invalid_seed_profile",
                           lambda: self.service.acquire("job-1", seed_profile="missing"))
        self.assertEqual(self.runtime.creates, [])
        # A name inside the root resolves to that directory and nothing else.
        self.assertEqual(self.service.acquire("job-1", seed_profile="profile")["session_id"], "job-1")
        self.assertEqual(self.runtime.creates[0]["seed_profile"], self.seed)
        # Without a configured root no seed is ever copied.
        bare = PoolService(FakeRuntime(), TOKEN)
        self.assertRefused(403, "seed_profile_forbidden",
                           lambda: bare.acquire("job-2", seed_profile=self.seed))
        self.assertEqual(bare.runtime.creates, [])

    def test_release_removes_container_and_volume(self):
        self.service.acquire("job-1")
        self.assertEqual(self.service.release("job-1"), {"session_id": "job-1", "released": True})
        self.assertEqual([c.container_id for c in self.runtime.removed], [f"{1:064x}"])
        self.assertEqual(self.runtime.removed[0].volume, volume_for("job-1"))
        self.assertEqual(self.service.health()["sessions"], 0)
        self.assertRefused(404, "unknown_session", lambda: self.service.release("job-1"))

    def test_release_is_not_forgotten_until_the_volume_is_gone(self):
        self.service.acquire("job-1")
        self.runtime.failing = "volume"
        self.assertRefused(503, "runtime_unavailable", lambda: self.service.release("job-1"))
        # The lease stays and the id cannot be reused until deletion is confirmed.
        self.assertRefused(409, "session_exists", lambda: self.service.acquire("job-1"))
        self.assertEqual(self.service.health()["sessions"], 1)
        self.runtime.failing = None
        self.assertEqual(self.service.release("job-1")["released"], True)
        self.assertEqual(len(self.runtime.removed), 2)

    def test_idle_expiry_removes_container(self):
        self.service.acquire("job-1")
        self.now = T0 + 1800 - 1
        self.assertEqual(self.service.expire_idle(), [])
        self.now = T0 + 1800 + 1
        self.assertEqual(self.service.expire_idle(), ["job-1"])
        self.assertEqual(len(self.runtime.removed), 1)
        self.assertRefused(404, "unknown_session", lambda: self.service.release("job-1"))

    def test_cap_reached_refuses_new_session_without_touching_runtime(self):
        self.service.acquire("job-1")
        self.service.acquire("job-2")
        self.assertRefused(409, "pool_full", lambda: self.service.acquire("job-3"))
        self.assertEqual(len(self.runtime.creates), 2)
        self.service.release("job-1")
        self.assertEqual(self.service.acquire("job-3")["session_id"], "job-3")
        self.assertEqual(PoolService(self.runtime, TOKEN).max_sessions, DEFAULT_MAX_SESSIONS)
        self.assertEqual(PoolService(self.runtime, TOKEN).ttl_seconds, DEFAULT_TTL_SECONDS)

    def test_low_disk_refuses_new_session(self):
        self.runtime.free_gb = 29.9
        self.assertRefused(503, "low_disk", lambda: self.service.acquire("job-1"))
        self.assertEqual(self.runtime.creates, [])
        self.runtime.free_gb = 30.0
        self.assertEqual(self.service.acquire("job-1")["session_id"], "job-1")

    def test_disk_query_failure_refuses_closed(self):
        self.runtime.failing = "disk"
        self.assertRefused(503, "runtime_unavailable", lambda: self.service.acquire("job-1"))
        self.assertEqual(self.runtime.creates, [])

    def test_failed_launch_frees_its_reservation(self):
        self.runtime.failing = "create"
        self.assertRefused(503, "runtime_unavailable", lambda: self.service.acquire("job-1"))
        self.assertEqual(self.service.health()["sessions"], 0)
        self.runtime.failing = None
        self.assertEqual(self.service.acquire("job-1")["session_id"], "job-1")

    def test_renew_extends_expiry(self):
        self.service.acquire("job-1")
        self.now = T0 + 1000
        renewed = self.service.renew("job-1")
        self.assertEqual(renewed["expires_at"], "2027-01-15T08:46:40Z")  # T0 + 1000 + 1800
        self.now = T0 + 2700  # past the original expiry, before the renewed one
        self.assertEqual(self.service.expire_idle(), [])
        self.now = T0 + 2800 + 1
        self.assertEqual(self.service.expire_idle(), ["job-1"])

    def test_renew_after_expiry_is_not_found(self):
        self.service.acquire("job-1")
        self.now = T0 + 1801
        self.assertRefused(404, "unknown_session", lambda: self.service.renew("job-1"))
        self.assertEqual(self.service.health()["sessions"], 0)

    def test_renew_does_not_resurrect_an_expired_lease_awaiting_cleanup(self):
        self.service.acquire("job-1")
        self.now = T0 + 1801
        self.runtime.failing = "remove"
        self.assertEqual(self.service.expire_idle(), [])
        self.assertRefused(404, "unknown_session", lambda: self.service.renew("job-1"))
        self.assertEqual(self.service.health()["sessions"], 1)
        self.runtime.failing = None
        self.assertRefused(404, "unknown_session", lambda: self.service.renew("job-1"))
        self.assertEqual(self.service.health()["sessions"], 0)

    def test_invalid_requests_never_reach_the_runtime(self):
        for bad_id in ("", "../x", "a b", "x" * 65, None, 7):
            self.assertRefused(400, "invalid_session_id", lambda bad_id=bad_id: self.service.acquire(bad_id))
        self.assertRefused(400, "invalid_seed_profile", lambda: self.service.acquire("job-1", seed_profile="relative/dir"))
        self.assertRefused(400, "invalid_seed_profile", lambda: self.service.acquire("job-1", seed_profile=7))
        self.assertRefused(400, "invalid_headful", lambda: self.service.acquire("job-1", headful="yes"))
        self.assertEqual(self.runtime.creates, [])
        self.service.acquire("job-1")
        self.assertRefused(409, "session_exists", lambda: self.service.acquire("job-1"))

    def test_failed_expiry_keeps_lease_for_next_sweep(self):
        self.service.acquire("job-1")
        self.now = T0 + 1801
        self.runtime.failing = "remove"
        self.assertEqual(self.service.expire_idle(), [])
        self.assertRefused(503, "runtime_unavailable", lambda: self.service.release("job-1"))
        self.assertEqual(self.service.health()["sessions"], 1)
        self.runtime.failing = None
        self.assertEqual(self.service.expire_idle(), ["job-1"])

    def test_slow_launch_does_not_hold_the_lease_lock(self):
        self.service.acquire("job-1")
        self.runtime.gate = (threading.Event(), threading.Event())
        results = []
        creator = threading.Thread(target=lambda: results.append(self.service.acquire("job-2")))
        creator.start()
        self.addCleanup(self.runtime.gate[1].set)
        self.assertTrue(self.runtime.gate[0].wait(5))
        # The blocked launch counts toward the cap but blocks nothing else.
        self.assertRefused(409, "pool_full", lambda: self.service.acquire("job-3"))
        self.now = T0 + 1700  # job-1 near its deadline; renewal and release still work
        self.assertEqual(self.service.renew("job-1")["expires_at"], format_utc(T0 + 1700 + 1800))
        self.assertEqual(self.service.release("job-1")["released"], True)
        self.assertEqual(self.service.health()["sessions"], 0)
        self.runtime.gate[1].set()
        creator.join(5)
        self.assertEqual(results[0]["session_id"], "job-2")
        self.assertEqual(self.service.health()["sessions"], 1)

    def test_reconcile_removes_orphaned_containers(self):
        orphan = Container("old", "f" * 64, volume_for("old"))
        self.runtime.orphans = [orphan]
        self.assertEqual(self.service.reconcile(), ["old"])
        self.assertEqual(self.runtime.removed, [orphan])
        # A leased container, or one whose launch is in flight, is left alone.
        self.service.acquire("job-1")
        self.runtime.orphans = [self.service.sessions["job-1"].container, Container("job-2", "e" * 64, volume_for("job-2"))]
        self.service.pending.add("job-2")
        self.assertEqual(self.service.reconcile(), [])
        self.runtime.failing = "list"
        self.assertRefused(503, "runtime_unavailable", self.service.reconcile)
        self.assertEqual(self.service.health()["sessions"], 1)

    def test_drain_removes_every_lease_and_refuses_new_work(self):
        self.service.acquire("job-1")
        self.service.acquire("job-2")
        self.assertEqual(sorted(self.service.drain()), ["job-1", "job-2"])
        self.assertEqual(len(self.runtime.removed), 2)
        self.assertRefused(503, "pool_draining", lambda: self.service.acquire("job-3"))

    def test_drain_keeps_leases_it_cannot_remove(self):
        self.service.acquire("job-1")
        self.runtime.failing = "remove"
        self.assertEqual(self.service.drain(), [])
        self.assertEqual(self.service.health()["sessions"], 1)

    def test_authorize_uses_bearer_token(self):
        self.assertTrue(self.service.authorize(f"Bearer {TOKEN}"))
        self.assertFalse(self.service.authorize(f"Bearer {TOKEN}x"))
        self.assertFalse(self.service.authorize(None))
        self.assertFalse(self.service.authorize(f"Basic {TOKEN}"))
        with self.assertRaises(ValueError):
            PoolService(self.runtime, "")

    def test_require_token_rejects_missing_or_short_tokens(self):
        for weak in ("", "x" * (MIN_TOKEN_LENGTH - 1)):
            with self.assertRaises(ValueError):
                require_token(weak)
        self.assertEqual(require_token(TOKEN), TOKEN)


class DockerRuntimeContractTests(unittest.TestCase):
    def test_run_args_pin_the_image_contract(self):
        runtime = DockerRuntime(job_label="ocean-1993", docker="docker --context colima",
                                advertise_host="100.64.0.5")
        self.assertEqual(runtime.docker, ["docker", "--context", "colima"])
        self.assertEqual(runtime.image, "ocean-browser:latest")
        args = runtime.run_args("job-1", True)
        self.assertEqual(args[0], "create")
        self.assertIn("--memory", args)
        self.assertEqual(args[args.index("--memory") + 1], MEMORY_LIMIT)
        self.assertEqual(args[args.index("--cpus") + 1], CPU_LIMIT)
        self.assertEqual(MEMORY_LIMIT, "2g")
        self.assertEqual(CPU_LIMIT, "1.5")
        self.assertEqual(args[args.index("--label") + 1], f"{JOB_LABEL}=ocean-1993")
        self.assertEqual(args[args.index("--label", args.index("--label") + 1) + 1], f"{SESSION_LABEL}=job-1")
        self.assertIn("100.64.0.5::9222", args)
        self.assertIn("100.64.0.5::6080", args)
        self.assertEqual(args[args.index("--volume") + 1], f"{volume_for('job-1')}:/profile")
        self.assertIn(PROFILE_ENV, args)
        self.assertNotIn("--mount", args)
        self.assertFalse(any(a.startswith("/") for a in args), "no host bind mounts")
        self.assertEqual(args[args.index("--env", args.index("--env") + 1) + 1], "OCEAN_BROWSER_HEADFUL=1")
        self.assertEqual(args[-1], "ocean-browser:latest")
        headless = runtime.run_args("job-1", False)
        self.assertNotIn("OCEAN_BROWSER_HEADFUL=1", headless)
        # Ports stay on loopback unless an address is advertised.
        self.assertIn("127.0.0.1::9222", DockerRuntime().run_args("job-1", False))

    def test_create_copies_the_seed_before_start_and_discards_failures(self):
        runtime = DockerRuntime(advertise_host="100.64.0.5")
        calls = []

        def fake_run(*args, check=True):
            calls.append(args)
            if args[0] == "create":
                return "a" * 64
            if args[0] == "port":
                return f"100.64.0.5:{49153 if args[2] == '9222/tcp' else 49154}"
            return ""

        runtime.run = fake_run
        runtime.cdp_ws_url = lambda host_port: f"ws://100.64.0.5:{host_port}/devtools/browser/x"
        container = runtime.create("job-1", True, "/seeds/profile")
        self.assertEqual([c[0] for c in calls], ["create", "cp", "start", "port", "port"])
        self.assertEqual(calls[1][1:], ("/seeds/profile/.", f"{'a' * 64}:/profile"))
        self.assertEqual(container.cdp_ws_url, "ws://100.64.0.5:49153/devtools/browser/x")
        self.assertEqual(container.vnc_url, "http://100.64.0.5:49154/vnc.html")

        calls.clear()

        def failing_run(*args, check=True):
            calls.append(args)
            if args[0] == "start":
                raise RuntimeUnavailable("docker start exited 1")
            return "b" * 64 if args[0] == "create" else ""

        runtime.run = failing_run
        with self.assertRaises(RuntimeUnavailable):
            runtime.create("job-2", False, None)
        # The failed launch discards its named container and volume.
        self.assertEqual([c[0] for c in calls], ["create", "start", "rm", "volume"])
        self.assertEqual(calls[-2][1:], ("-f", "b" * 64))
        self.assertEqual(calls[-1][1:], ("rm", volume_for("job-2")))

    def test_remove_requires_confirmed_volume_deletion(self):
        runtime = DockerRuntime()
        container = Container("job-1", "a" * 64, volume_for("job-1"))
        calls = []
        state = {"volume_gone": False}

        def fake_run(*args, check=True):
            calls.append(args)
            if args[:2] == ("volume", "rm") and not state["volume_gone"]:
                raise RuntimeUnavailable("docker volume rm exited 1")
            if args[:2] == ("volume", "inspect"):
                return "" if state["volume_gone"] else "[{}]"
            return ""

        runtime.run = fake_run
        with self.assertRaises(RuntimeUnavailable):
            runtime.remove(container)
        self.assertEqual([c[:2] for c in calls], [("rm", "-f"), ("volume", "rm"), ("volume", "inspect")])
        state["volume_gone"] = True  # an already-gone volume makes the retry an idempotent success
        runtime.remove(container)
        self.assertEqual([c[:2] for c in calls[-2:]], [("rm", "-f"), ("volume", "rm")])

    def test_list_containers_asks_for_full_ids_within_the_job(self):
        runtime = DockerRuntime(job_label="ocean-1993")
        calls = []

        def fake_run(*args, check=True):
            calls.append(args)
            return f"{'a' * 64}\tjob-1\n{'b' * 64}\tjob-2"

        runtime.run = fake_run
        found = runtime.list_containers()
        self.assertIn("--no-trunc", calls[0])
        self.assertIn(f"label={JOB_LABEL}=ocean-1993", calls[0])
        self.assertIn(f"label={SESSION_LABEL}", calls[0])
        self.assertEqual([c.container_id for c in found], ["a" * 64, "b" * 64])

    def test_docker_failures_hide_stderr(self):
        runtime = DockerRuntime(docker="definitely-not-a-docker-binary")
        with self.assertRaises(RuntimeUnavailable) as caught:
            runtime.disk_free_gb()
        self.assertEqual(str(caught.exception), "docker run failed: FileNotFoundError")
        with self.assertRaises(RuntimeUnavailable) as caught:
            runtime.run("ps")
        self.assertEqual(str(caught.exception), "docker ps failed: FileNotFoundError")


class PoolHTTPTests(unittest.TestCase):
    def setUp(self):
        self.now = T0
        self.service = PoolService(FakeRuntime(), TOKEN, max_sessions=2, ttl_seconds=1800,
                                   clock=lambda: self.now)
        self.server = PoolHTTPServer(("127.0.0.1", 0), self.service)
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        self.thread.start()
        self.addCleanup(self.stop_server)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def stop_server(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def request(self, method, path, body=None, token=TOKEN, raw=None):
        headers = {}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
        req = urllib.request.Request(self.url + path, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as response:
                return response.status, json.loads(response.read())
        except urllib.error.HTTPError as error:
            with error:
                return error.code, json.loads(error.read())

    def test_every_endpoint_rejects_missing_or_wrong_token(self):
        for method, path in (("GET", "/health"), ("POST", "/sessions"), ("DELETE", "/sessions/job-1"), ("POST", "/sessions/job-1/renew")):
            for token in (None, "wrong-token-0123456789"):
                status, body = self.request(method, path, body={"session_id": "job-1"}, token=token)
                self.assertEqual((status, body["error"]), (401, "unauthorized"), (method, path, token))
        self.assertEqual(self.service.health()["sessions"], 0)

    def test_lease_lifecycle_over_http(self):
        status, lease = self.request("POST", "/sessions", {"session_id": "job-1", "headful": False})
        self.assertEqual(status, 201)
        self.assertEqual(sorted(lease), ["cdp_ws_url", "expires_at", "session_id", "ttl_seconds", "vnc_url"])
        self.assertEqual(lease["expires_at"], format_utc(T0 + 1800))
        status, health = self.request("GET", "/health")
        self.assertEqual((status, health["sessions"], health["max_sessions"]), (200, 1, 2))
        self.now = T0 + 600
        status, renewed = self.request("POST", "/sessions/job-1/renew")
        self.assertEqual((status, renewed["session_id"]), (200, "job-1"))
        # Renewal extends the expiry by the TTL from the renewal time, whatever the wall clock.
        self.assertEqual(renewed["expires_at"], format_utc(T0 + 600 + 1800))
        self.assertNotEqual(renewed["expires_at"], lease["expires_at"])
        self.assertEqual(self.request("DELETE", "/sessions/job-1")[0], 200)
        self.assertEqual(self.request("DELETE", "/sessions/job-1")[0], 404)
        self.assertEqual(self.request("POST", "/sessions/job-9/renew")[0], 404)

    def test_bad_requests_and_methods(self):
        self.assertEqual(self.request("POST", "/sessions", raw=b"not json")[1]["error"], "invalid_json")
        self.assertEqual(self.request("POST", "/sessions", {})[1]["error"], "invalid_session_id")
        self.assertEqual(self.request("POST", "/sessions", {"session_id": "../x"})[0], 400)
        self.assertEqual(self.request("GET", "/sessions")[0], 405)
        self.assertEqual(self.request("DELETE", "/health")[0], 405)
        self.assertEqual(self.request("DELETE", "/health")[0], 405)
        self.assertEqual(self.request("GET", "/nope")[0], 404)
        self.assertEqual(self.request("POST", "/health")[0], 405)
        self.assertEqual(self.service.health()["sessions"], 0)

    def exchange(self, conn, method, path, body=None, headers=None):
        conn.request(method, path, body, headers or {})
        with conn.getresponse() as response:
            return response.status, response.getheader("Connection"), response.read()

    def test_keep_alive_connections_stay_in_sync(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.server.server_address[1], timeout=5)
        self.addCleanup(conn.close)
        auth = {"Authorization": f"Bearer {TOKEN}"}
        status, _, _ = self.exchange(conn, "POST", "/sessions", json.dumps({"session_id": "job-1"}), auth)
        self.assertEqual(status, 201)
        # A body on a route that ignores it is consumed before the next request.
        status, connection, _ = self.exchange(conn, "POST", "/sessions/job-1/renew", "{}", auth)
        self.assertEqual((status, connection), (200, None))
        status, connection, raw = self.exchange(conn, "GET", "/health", headers=auth)
        self.assertEqual((status, connection, json.loads(raw)["sessions"]), (200, None, 1))
        # A rejected body is consumed too, so keep-alive survives a 401.
        status, connection, _ = self.exchange(conn, "POST", "/sessions/job-1/renew", "{}")
        self.assertEqual((status, connection), (401, None))
        # A rejection that leaves the body unread closes the connection instead.
        status, connection, raw = self.exchange(
            conn, "POST", "/health", "", {"Authorization": f"Bearer {TOKEN}",
                                          "Content-Length": str(MAX_BODY_BYTES + 1)})
        self.assertEqual((status, connection), (413, "close"))
        self.assertEqual(json.loads(raw)["error"], "too_large")
        self.assertEqual(self.service.health()["sessions"], 1)


if __name__ == "__main__":
    unittest.main()
