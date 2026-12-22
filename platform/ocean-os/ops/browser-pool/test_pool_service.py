"""Lease-model checks against a fake runtime, plus the exact docker argv contract.

``unittest discover -s ops/browser-pool`` puts this directory on ``sys.path``
(the directory name has a hyphen, so it is not an importable package).
"""

import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import pool_service as pool  # noqa: E402  (import after sys.path)

TOKEN = "pool-token-0123456789abcdef"
NOW = 1_800_000_000.0


class FakeRuntime:
    """Stands in for DockerRuntime: records calls, counts live containers, never runs docker."""

    def __init__(self, free_gb=100.0):
        self.free_gb = free_gb
        self.free_error = None
        self.fail_create = False
        self.created = []
        self.removed = []
        self.removals = 0
        self.created_count = 0
        self.volumes = set()
        self.networks = set()
        self.dead = set()
        self.vanished = set()
        self.fail_remove = set()
        self.network_removals = []
        self.volume_removals = []
        self.leaks = set()
        self.probes = []
        self.probe_error = None
        self.egress_error = None  # None: the probe box reached the internet
        self.egress_fixes = 0
        self.fix_works = False
        self.fix_returns = False
        self.vnc_passwords = {}
        self.down = False  # Docker does not answer until start_engine succeeds
        self.starts = 0
        self.start_works = True

    def create(self, session_id, headful, seed_profile=None, vnc_passwords=None):
        if self.fail_create:
            raise pool.RuntimeUnavailable("docker run exited 125")
        self.created.append((session_id, headful, seed_profile))
        self.vnc_passwords[session_id] = vnc_passwords
        self.created_count += 1
        self.volumes.add(pool.volume_for(session_id))
        self.networks.add(session_id)
        return pool.Container(session_id, f"cid-{session_id}", 40000 + self.created_count,
                              50000 + self.created_count, f"/devtools/browser/fake-{session_id}")

    def remove(self, container):
        self.removals += 1
        if container.session_id in self.fail_remove:
            raise pool.RuntimeUnavailable(f"volume {pool.volume_for(container.session_id)} still present after removal")
        self.removed.append(container.session_id)
        self.volumes.discard(pool.volume_for(container.session_id))
        self.remove_network(container.session_id)

    def remove_network(self, session_id):
        self.network_removals.append(session_id)
        self.networks.discard(session_id)

    def list_networks(self):
        return sorted(self.networks)

    def probe_isolation(self, probe_id, targets):
        self.probes.append((probe_id, tuple(targets)))
        if self.probe_error is not None:
            raise self.probe_error
        return [t for t in targets if t in self.leaks], self.egress_error

    def answers(self):
        return not self.down

    def start_engine(self):
        self.starts += 1
        self.down = self.down and not self.start_works
        return self.start_works

    def ensure_egress_rules(self):
        self.egress_fixes += 1
        if self.fix_works:
            self.leaks = set()
            self.egress_error = None
        return self.fix_returns

    def list_volumes(self):
        return sorted(v[len(pool.VOLUME_PREFIX):] for v in self.volumes)

    def remove_volume(self, session_id):
        self.volume_removals.append(session_id)
        self.volumes.discard(pool.volume_for(session_id))

    def list_containers(self):
        if self.down:
            raise pool.RuntimeUnavailable("docker ps exited 1")
        return self._live_containers()

    def _live_containers(self):
        return [pool.Container(s, f"cid-{s}", 40000, 50000, running=s not in self.dead)
                for s in self._live if s not in self.vanished]

    def disk_free_gb(self):
        if self.free_error is not None:
            raise self.free_error
        return self.free_gb

    @property
    def _live(self):
        return [s for (s, _, _) in self.created if s not in self.removed]


class PoolServiceTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.seed_root = self.root / "seeds"
        (self.seed_root / "default").mkdir(parents=True)
        (self.seed_root / "default" / "Preferences").write_text("{}", encoding="utf-8")
        (self.root / "outside").mkdir()
        self.now = NOW
        self.runtime = FakeRuntime()
        self.pool = pool.PoolService(self.runtime, TOKEN, self.seed_root, max_sessions=2, clock=self._tick)

    def _tick(self):
        return self.now

    def assertPoolError(self, status, code, call):
        with self.assertRaises(pool.PoolError) as caught:
            call()
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))
        return caught.exception


class LeaseModelTests(PoolServiceTests):
    def test_acquire_creates_container_and_lease(self):
        lease = self.pool.acquire("alpha")
        self.assertEqual(self.runtime.created, [("alpha", False, None)])
        self.assertEqual((lease.session_id, lease.container.cdp_port, lease.container.vnc_port), ("alpha", 40001, 50001))
        self.assertEqual(lease.expires_at, NOW + pool.DEFAULT_TTL_SECONDS)
        self.assertEqual(self.pool.lease("alpha"), lease)

    def test_acquire_headful_with_seed_passes_both_to_runtime(self):
        seed = self.pool.resolve_seed(str(self.seed_root / "default"))
        lease = self.pool.acquire("beta", seed, headful=True)
        self.assertEqual(self.runtime.created, [("beta", True, str((self.seed_root / "default").resolve()))])
        self.assertTrue(lease.headful)
        self.assertEqual(self.pool.lease("beta").container.container_id, "cid-beta")

    def test_acquire_same_session_twice_is_409(self):
        self.pool.acquire("alpha")
        self.assertPoolError(409, "session_exists", lambda: self.pool.acquire("alpha"))
        self.assertEqual(len(self.runtime.created), 1)

    def test_release_removes_container_and_lease(self):
        self.pool.acquire("alpha")
        lease = self.pool.release("alpha")
        self.assertEqual(lease.session_id, "alpha")
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertIsNone(self.pool.lease("alpha"))

    def test_release_unknown_session_is_404(self):
        self.assertPoolError(404, "not_found", lambda: self.pool.release("ghost"))

    def test_idle_lease_expires_and_removes_container(self):
        self.pool.acquire("alpha")
        self.now += pool.DEFAULT_TTL_SECONDS + 1
        self.assertEqual(self.pool.expire_idle(), 1)
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertIsNone(self.pool.lease("alpha"))
        self.assertEqual(self.pool.expire_idle(), 0)

    def test_live_lease_is_not_expired(self):
        self.pool.acquire("alpha")
        self.now += pool.DEFAULT_TTL_SECONDS - 1
        self.assertEqual(self.pool.expire_idle(), 0)
        self.assertEqual(self.runtime.removed, [])

    def test_capacity_reached_is_429(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.assertPoolError(429, "capacity_reached", lambda: self.pool.acquire("gamma"))
        self.assertEqual(len(self.runtime.created), 2)
        self.pool.release("alpha")
        self.pool.acquire("gamma")
        self.assertEqual(len(self.runtime.created), 3)

    def test_low_disk_refuses_before_creating_anything(self):
        self.runtime.free_gb = pool.DEFAULT_MIN_FREE_GB - 0.5
        self.assertPoolError(507, "low_disk", lambda: self.pool.acquire("alpha"))
        self.assertEqual(self.runtime.created, [])
        self.assertIsNone(self.pool.lease("alpha"))

    def test_disk_query_failure_refuses_closed(self):
        self.runtime.free_error = RuntimeError("docker info exploded")
        self.assertPoolError(503, "runtime_unavailable", lambda: self.pool.acquire("alpha"))
        self.assertEqual(self.runtime.created, [])

    def test_failed_launch_frees_reservation(self):
        self.runtime.fail_create = True
        self.assertPoolError(503, "runtime_unavailable", lambda: self.pool.acquire("alpha"))
        self.assertIsNone(self.pool.lease("alpha"))
        self.assertEqual(self.pool.leases(), [])
        self.runtime.fail_create = False
        self.pool.acquire("alpha")
        self.assertEqual(len(self.runtime.created), 1)

    def test_renew_extends_expiry_by_ttl(self):
        lease = self.pool.acquire("alpha")
        self.now += 100
        self.assertIs(self.pool.renew("alpha"), lease)
        self.assertEqual(lease.expires_at, NOW + 100 + pool.DEFAULT_TTL_SECONDS)
        self.assertEqual(self.pool.expire_idle(), 0)
        self.assertEqual(self.runtime.removed, [])

    def test_renew_after_expiry_is_404(self):
        self.pool.acquire("alpha")
        self.now += pool.DEFAULT_TTL_SECONDS + 1
        self.assertPoolError(404, "not_found", lambda: self.pool.renew("alpha"))
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertIsNone(self.pool.lease("alpha"))

    def test_renew_unknown_session_is_404(self):
        self.assertPoolError(404, "not_found", lambda: self.pool.renew("ghost"))

    def test_reconcile_removes_orphaned_containers_only(self):
        self.pool.acquire("alpha")
        orphan = pool.Container("orphan", "cid-orphan", 40000, 50000)
        with patch.object(self.runtime, "list_containers", return_value=[self.pool.lease("alpha").container, orphan]):
            self.assertEqual(self.pool.reconcile(), 1)
        self.assertEqual(self.runtime.removed, ["orphan"])
        self.assertIsNotNone(self.pool.lease("alpha"))

    def test_drain_releases_every_lease_and_refuses_new_ones(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.assertEqual(self.pool.drain(), 2)
        self.assertEqual(sorted(self.runtime.removed), ["alpha", "beta"])
        self.assertEqual(self.pool.leases(), [])
        self.assertPoolError(503, "draining", lambda: self.pool.acquire("gamma"))
        self.assertEqual(self.pool.health()["status"], "draining")

    def test_drain_removes_containers_no_lease_owns(self):
        orphan = pool.Container("orphan", "cid-orphan", 40000, 50000)
        with patch.object(self.runtime, "list_containers", return_value=[orphan]):
            self.assertEqual(self.pool.drain(), 1)
        self.assertEqual(self.runtime.removed, ["orphan"])

    def test_invalid_session_id_is_400(self):
        for bad in ("", "-lead", "has space", "a/b", "x" * 65, 7, None):
            with self.assertRaises(pool.PoolError) as caught:
                self.pool.acquire(bad)
            self.assertEqual(caught.exception.status, 400)
        self.assertEqual(self.runtime.created, [])


class AccessAndSeedTests(PoolServiceTests):
    def test_authorize_accepts_matching_bearer_token(self):
        self.assertTrue(self.pool.authorize(f"Bearer {TOKEN}"))

    def test_authorize_rejects_wrong_missing_or_malformed_tokens(self):
        for header in ("Bearer nope", "Bearer", "", TOKEN, f"Basic {TOKEN}", None, f"Bearer {TOKEN}x"):
            with self.assertRaises(pool.PoolError) as caught:
                self.pool.authorize(header)
            self.assertEqual(caught.exception.status, 401)

    def test_authorize_uses_constant_time_compare(self):
        with patch.object(pool.hmac, "compare_digest", return_value=True) as compare:
            self.assertTrue(self.pool.authorize(f"Bearer {TOKEN}"))
        compare.assert_called_once_with(TOKEN.encode("utf-8"), TOKEN.encode("utf-8"))

    def test_short_or_malformed_pool_token_is_refused_at_construction(self):
        for bad in ("short", "", "has space in it", "a" * 16 + "\n"):
            with self.assertRaises(pool.PoolError) as caught:
                pool.PoolService(self.runtime, bad, self.seed_root)
            self.assertEqual(caught.exception.status, 500)

    def test_seed_inside_root_resolves(self):
        self.assertEqual(self.pool.resolve_seed(str(self.seed_root / "default")), str((self.seed_root / "default").resolve()))
        for root in (self.seed_root, self.seed_root / "default" / ".."):  # the root itself is not a seed
            self.assertPoolError(403, "seed_outside_root", lambda: self.pool.resolve_seed(str(root)))

    def test_seed_outside_root_is_403_even_via_dotdot(self):
        self.assertPoolError(403, "seed_outside_root", lambda: self.pool.resolve_seed(str(self.root / "outside")))
        self.assertPoolError(403, "seed_outside_root", lambda: self.pool.resolve_seed(str(self.seed_root / ".." / "outside")))
        link = self.seed_root / "escape"
        os.symlink(self.root / "outside", link)
        self.assertPoolError(403, "seed_outside_root", lambda: self.pool.resolve_seed(str(link)))

    def test_symlink_inside_root_pointing_within_root_resolves(self):
        os.symlink(self.seed_root / "default", self.seed_root / "alias")
        self.assertEqual(self.pool.resolve_seed(str(self.seed_root / "alias")), str(self.seed_root / "default"))

    def test_missing_seed_is_400(self):
        self.assertPoolError(400, "invalid_seed", lambda: self.pool.resolve_seed(str(self.seed_root / "nope")))
        self.assertPoolError(400, "invalid_seed", lambda: self.pool.acquire("alpha", seed_profile=str(self.seed_root / "nope")))
        self.assertEqual(self.runtime.created, [])

    def test_acquire_refuses_seed_outside_root(self):
        self.assertPoolError(403, "seed_outside_root", lambda: self.pool.acquire("alpha", seed_profile=str(self.root / "outside")))
        self.assertEqual(self.runtime.created, [])
        self.assertEqual(self.pool.leases(), [])


class VncAndDocumentTests(PoolServiceTests):
    def test_each_lease_gets_distinct_control_and_view_passwords_passed_to_runtime(self):
        alpha = self.pool.acquire("alpha")
        beta = self.pool.acquire("beta")
        self.assertEqual(self.runtime.vnc_passwords["alpha"], (alpha.vnc_password, alpha.view_password))
        for lease in (alpha, beta):
            self.assertRegex(lease.vnc_password, r"^[A-Za-z0-9]{8}$")
            self.assertRegex(lease.view_password, r"^[A-Za-z0-9]{8}$")
            self.assertNotEqual(lease.vnc_password, lease.view_password)
        self.assertNotEqual(alpha.vnc_password, beta.vnc_password)
        self.assertNotIn(alpha.vnc_password, repr(alpha))
        self.assertNotIn(alpha.view_password, repr(alpha))

    def test_new_vnc_passwords_never_returns_equal_pair(self):
        letters = iter("A" * 16 + "A" * 8 + "B" * 8)
        with patch.object(pool.secrets, "choice", side_effect=lambda alphabet: next(letters)):
            self.assertEqual(pool.new_vnc_passwords(), ("AAAAAAAA", "BBBBBBBB"))

    def test_vnc_passfile_marks_the_second_password_view_only(self):
        self.assertEqual(pool.vnc_passfile("Ctl12345", "View6789"), "Ctl12345\n__BEGIN_VIEWONLY__\nView6789\n")
        for control, view in (("Ctl12345", "Ctl12345"), ("short", "View6789"), ("Ctl1234\n", "View6789"),
                              ("Ctl12345", "View678#"), (None, "View6789")):
            with self.assertRaises(ValueError):
                pool.vnc_passfile(control, view)

    def test_session_document_contract(self):
        lease = self.pool.acquire("alpha")
        control, view = lease.vnc_password, lease.view_password
        self.assertEqual(pool.session_document(lease, "127.0.0.1"), {
            "cdp_ws_url": "ws://127.0.0.1:40001/devtools/browser/fake-alpha",
            "vnc_url": f"http://127.0.0.1:50001/vnc.html#autoconnect=1&view_only=0&password={control}",
            "vnc_view_url": f"http://127.0.0.1:50001/vnc.html#autoconnect=1&view_only=1&password={view}",
            "expires_at": pool.format_utc(NOW + pool.DEFAULT_TTL_SECONDS),
        })

    def test_session_document_keeps_secrets_out_of_the_query_string(self):
        document = pool.session_document(self.pool.acquire("alpha"), "127.0.0.1")
        for key in ("vnc_url", "vnc_view_url"):
            self.assertNotIn("?", document[key])
            self.assertIn("#", document[key])
            self.assertLess(document[key].index("#"), document[key].index("password="))

    def test_session_document_brackets_ipv6_advertise_host(self):
        document = pool.session_document(self.pool.acquire("alpha"), "::1")
        self.assertTrue(document["cdp_ws_url"].startswith("ws://[::1]:40001/"))
        self.assertTrue(document["vnc_view_url"].startswith("http://[::1]:50001/vnc.html#"))

    def test_renewed_lease_document_carries_the_new_expiry(self):
        self.pool.acquire("alpha")
        self.now += 100
        document = pool.session_document(self.pool.renew("alpha"), "127.0.0.1")
        self.assertEqual(document["expires_at"], pool.format_utc(NOW + 100 + pool.DEFAULT_TTL_SECONDS))

    def test_list_sessions_shape_order_and_in_flight_exclusion(self):
        self.assertEqual(self.pool.list_sessions("127.0.0.1"), {"sessions": []})
        beta = self.pool.acquire("beta", headful=True)
        self.now += 5
        alpha = self.pool.acquire("alpha")
        self.pool._leases["gamma"] = pool.Lease("gamma", 0.0, 0.0)  # reservation still launching
        listed = self.pool.list_sessions("127.0.0.1")["sessions"]
        self.assertEqual([s["session_id"] for s in listed], ["beta", "alpha"])
        self.assertEqual(listed[0], {
            "session_id": "beta",
            "vnc_url": pool.session_document(beta, "127.0.0.1")["vnc_url"],
            "vnc_view_url": pool.session_document(beta, "127.0.0.1")["vnc_view_url"],
            "expires_at": pool.format_utc(NOW + pool.DEFAULT_TTL_SECONDS),
            "headful": True,
        })
        self.assertFalse(listed[1]["headful"])
        self.assertIn(alpha.view_password, listed[1]["vnc_view_url"])

    def test_list_sessions_drops_released_sessions(self):
        self.pool.acquire("alpha")
        self.pool.release("alpha")
        self.assertEqual(self.pool.list_sessions("127.0.0.1"), {"sessions": []})


class IsolationAndReapingTests(PoolServiceTests):
    def test_each_session_gets_its_own_network(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.assertEqual(self.runtime.networks, {"alpha", "beta"})

    def test_network_is_removed_on_release_expiry_and_drain(self):
        self.pool.acquire("alpha")
        self.pool.release("alpha")
        self.assertEqual(self.runtime.networks, set())
        self.pool.acquire("beta")
        self.now += pool.DEFAULT_TTL_SECONDS + 1
        self.pool.expire_idle()
        self.assertEqual(self.runtime.networks, set())
        self.pool.acquire("gamma")
        self.pool.drain()
        self.assertEqual(self.runtime.networks, set())

    def test_orphan_network_is_removed_but_a_launching_session_keeps_its_own(self):
        self.runtime.networks |= {"orphan", "launching"}
        self.pool._leases["launching"] = pool.Lease("launching", 0.0, 0.0)  # reservation still launching
        self.pool.acquire("alpha")
        self.assertEqual(self.pool.reconcile(), 0)
        self.assertEqual(self.runtime.networks, {"alpha", "launching"})
        self.assertEqual(self.runtime.network_removals, ["orphan"])

    def test_exited_container_is_reaped_and_frees_its_slot(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.runtime.dead.add("alpha")
        self.assertEqual(self.pool.reconcile(), 1)
        self.assertIsNone(self.pool.lease("alpha"))
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertNotIn("alpha", self.runtime.networks)
        self.assertNotIn(pool.volume_for("alpha"), self.runtime.volumes)
        self.pool.acquire("gamma")  # max_sessions is 2: the slot really is free
        self.assertPoolError(404, "not_found", lambda: self.pool.renew("alpha"))

    def test_vanished_container_ends_its_lease_and_cleans_up(self):
        self.pool.acquire("alpha")
        self.runtime.vanished.add("alpha")
        self.assertEqual(self.pool.reconcile(), 1)
        self.assertIsNone(self.pool.lease("alpha"))
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertNotIn("alpha", self.runtime.networks)

    def test_docker_short_ids_match_full_lease_ids(self):
        lease = self.pool.acquire("alpha")
        lease.container.container_id = "cid-alpha" + "0" * 50
        self.assertEqual(self.pool.reconcile(), 0)
        self.assertIsNotNone(self.pool.lease("alpha"))

    def test_reconcile_attempts_every_removal_before_raising(self):
        orphans = [pool.Container(s, f"cid-{s}", 0, 0) for s in ("stuck", "next")]
        self.runtime.fail_remove.add("stuck")
        with patch.object(self.runtime, "list_containers", return_value=orphans):
            self.assertPoolError(503, "runtime_unavailable", self.pool.reconcile)
        self.assertEqual(self.runtime.removed, ["next"])

    def test_failed_expiry_removal_is_retried_by_reconcile(self):
        self.pool.acquire("alpha")
        self.runtime.fail_remove.add("alpha")
        self.now += pool.DEFAULT_TTL_SECONDS + 1
        self.assertPoolError(503, "runtime_unavailable", self.pool.expire_idle)
        self.assertIsNone(self.pool.lease("alpha"))
        self.runtime.fail_remove.clear()
        self.assertEqual(self.pool.reconcile(), 1)
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertEqual(self.runtime.networks, set())

    def test_drain_retries_a_failed_removal_through_reconcile(self):
        self.pool.acquire("alpha")
        calls = []
        original = self.runtime.remove

        def flaky(container):
            calls.append(container.session_id)
            if len(calls) == 1:
                raise pool.RuntimeUnavailable("busy")
            return original(container)

        with patch.object(self.runtime, "remove", side_effect=flaky):
            self.assertEqual(self.pool.drain(), 2)
        self.assertEqual(calls, ["alpha", "alpha"])
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertEqual(self.runtime.networks, set())


class ConcurrencyAndOrphanTests(PoolServiceTests):
    """No docker call under the pool lock, reservation identity, busy sessions and labelled volumes."""

    def gate_create(self):
        """Make runtime.create block until the returned event is set; returns (entered, release)."""
        entered, release = threading.Event(), threading.Event()
        original = self.runtime.create

        def gated(*args, **kwargs):
            entered.set()
            self.assertTrue(release.wait(5))
            return original(*args, **kwargs)

        patcher = patch.object(self.runtime, "create", side_effect=gated)
        patcher.start()
        self.addCleanup(patcher.stop)
        return entered, release

    def run_in_thread(self, call):
        result = {}

        def target():
            try:
                result["value"] = call()
            except Exception as exc:  # noqa: BLE001 - reported to the test
                result["error"] = exc

        thread = threading.Thread(target=target, daemon=True)
        thread.start()
        return thread, result

    def test_reacquire_while_a_released_launch_is_in_flight_is_409_and_nothing_leaks(self):
        entered, release = self.gate_create()
        first, result = self.run_in_thread(lambda: self.pool.acquire("x"))
        self.assertTrue(entered.wait(5))
        self.pool.release("x")  # the client gave up on the slow launch
        self.assertPoolError(409, "session_busy", lambda: self.pool.acquire("x"))
        release.set()
        first.join(5)
        self.assertEqual((result["error"].status, result["error"].code), (503, "launch_aborted"))
        self.assertEqual(self.runtime.removed, ["x"])  # the late container was removed, not leaked
        lease = self.pool.acquire("x")  # and the id is free again
        self.assertEqual(self.pool.lease("x"), lease)
        self.assertEqual(self.runtime.created_count, 2)

    def test_a_reservation_is_only_filled_if_it_is_still_the_same_object(self):
        entered, release = self.gate_create()
        first, result = self.run_in_thread(lambda: self.pool.acquire("x"))
        self.assertTrue(entered.wait(5))
        impostor = pool.Lease("x", 0.0, 0.0)
        with self.pool._lock:
            self.pool._leases["x"] = impostor
        release.set()
        first.join(5)
        self.assertEqual(result["error"].code, "launch_aborted")
        self.assertIsNone(impostor.container)
        self.assertIs(self.pool.lease("x"), impostor)

    def test_docker_calls_never_hold_the_pool_lock(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        slow = threading.Event()
        original_list = self.runtime.list_containers

        def slow_list():
            slow.set()
            time.sleep(1.5)
            return original_list()

        with patch.object(self.runtime, "list_containers", side_effect=slow_list):
            thread, _ = self.run_in_thread(self.pool.reconcile)
            self.assertTrue(slow.wait(5))
            started = time.monotonic()
            self.assertIsNotNone(self.pool.lease("alpha"))
            self.pool.renew("alpha")
            self.pool.list_sessions("127.0.0.1")
            self.assertLess(time.monotonic() - started, 0.5)
            thread.join(5)
        original_remove = self.runtime.remove

        def slow_remove(container):
            slow.set()
            time.sleep(1.5)
            return original_remove(container)

        slow.clear()
        with patch.object(self.runtime, "remove", side_effect=slow_remove):
            thread, _ = self.run_in_thread(lambda: self.pool.release("alpha"))
            self.assertTrue(slow.wait(5))
            started = time.monotonic()
            self.pool.renew("beta")
            self.assertPoolError(409, "session_busy", lambda: self.pool.acquire("alpha"))
            self.assertLess(time.monotonic() - started, 0.5)
            thread.join(5)
        self.pool.acquire("alpha")

    def test_a_lease_launched_after_the_listing_is_not_reaped(self):
        self.pool.acquire("alpha")
        original_list = self.runtime.list_containers

        def list_then_launch():
            listed = original_list()
            self.pool.acquire("late")  # finishes after docker ps answered
            return listed

        with patch.object(self.runtime, "list_containers", side_effect=list_then_launch):
            self.assertEqual(self.pool.reconcile(), 0)
        self.assertIsNotNone(self.pool.lease("late"))
        self.assertEqual(self.runtime.removed, [])

    def test_ended_flag_is_set_on_every_exit_path(self):
        released = self.pool.acquire("a")
        self.pool.release("a")
        self.assertTrue(released.ended)
        expired = self.pool.acquire("b")
        self.now += pool.DEFAULT_TTL_SECONDS + 1
        self.pool.expire_idle()
        self.assertTrue(expired.ended)
        reaped = self.pool.acquire("c")
        self.runtime.dead.add("c")
        self.pool.reconcile()
        self.assertTrue(reaped.ended)
        drained = self.pool.acquire("d")
        self.pool.drain()
        self.assertTrue(drained.ended)

    def test_orphan_volumes_are_removed_but_launching_and_leased_sessions_keep_theirs(self):
        self.pool.acquire("alpha")
        self.runtime.volumes |= {pool.volume_for("orphan"), pool.volume_for("launching")}
        with self.pool._lock:
            self.pool._busy.add("launching")
        self.pool.reconcile()
        self.assertEqual(self.runtime.volume_removals, ["orphan"])
        self.assertEqual(self.runtime.list_volumes(), ["alpha", "launching"])

    def test_someone_elses_failed_expiry_does_not_fail_my_renew(self):
        self.pool.acquire("alpha")
        self.now += pool.DEFAULT_TTL_SECONDS - 10
        self.pool.acquire("beta")
        self.runtime.fail_remove.add("alpha")
        self.now += 20
        self.assertEqual(self.pool.renew("beta").session_id, "beta")
        self.assertIsNone(self.pool.lease("alpha"))  # dropped; reconcile retries the removal
        self.runtime.fail_remove.clear()
        self.pool.reconcile()
        self.assertIn("alpha", self.runtime.removed)


class IsolationCheckTests(PoolServiceTests):
    """B1: prove boxes cannot reach the pool host; self-fix once; then refuse leases."""

    TARGETS = ("192.168.5.2:40999", "100.101.102.103:8765")

    def test_without_a_configured_check_nothing_is_probed(self):
        self.pool.acquire("alpha")
        self.assertIsNone(self.pool.check_isolation())
        self.assertIsNone(self.pool.check_isolation_if_due())
        self.assertEqual(self.runtime.probes, [])
        self.assertIsNone(self.pool.health()["isolation"])

    def test_a_runtime_down_for_three_sweeps_is_started_and_isolation_proven_again(self):
        self.pool.configure_isolation(self.TARGETS)
        self.assertTrue(self.pool.check_isolation()["ok"])
        with patch.object(pool, "_log"):
            self.runtime.down = True
            self.assertEqual([self.pool.recover_runtime() for _ in range(2)], [False, False])
            self.runtime.down = False
            self.assertFalse(self.pool.recover_runtime())  # it answered: a short outage is not counted on
            self.runtime.down = True
            self.assertEqual([self.pool.recover_runtime() for _ in range(3)], [False, False, True])
        self.assertEqual(self.runtime.starts, 1)
        with self.assertRaises(pool.PoolError) as caught:
            self.pool.acquire("s1")
        self.assertEqual((caught.exception.status, caught.exception.code), (503, "isolation_failed"))
        self.assertTrue(self.pool.check_isolation_if_due()["ok"])
        self.pool.acquire("s1")

    def test_an_outage_someone_else_ends_still_needs_a_new_isolation_proof(self):
        self.pool.configure_isolation(self.TARGETS)
        self.assertTrue(self.pool.check_isolation()["ok"])
        self.runtime.down = True
        self.pool.recover_runtime()
        self.runtime.down, self.runtime.leaks = False, set(self.TARGETS)  # back, without its firewall
        self.pool.recover_runtime()
        self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("s1"))
        self.pool.check_isolation_if_due()
        self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("s1"))
        self.assertEqual(self.runtime.starts, 0)

    def test_a_box_launched_while_isolation_is_lost_is_removed_not_leased(self):
        self.pool.configure_isolation(self.TARGETS)
        self.pool.check_isolation()
        create = self.runtime.create

        def create_during_outage(*args, **kwargs):
            box = create(*args, **kwargs)
            self.runtime.down = True
            self.pool.recover_runtime()
            self.runtime.down = False
            return box

        with patch.object(self.runtime, "create", side_effect=create_during_outage):
            self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("s1"))
        self.assertIn("s1", self.runtime.removed)
        self.pool.check_isolation_if_due()
        self.pool.acquire("s1")  # the session is free again

    def test_a_runtime_that_cannot_start_is_tried_again_and_never_while_draining(self):
        self.runtime.down, self.runtime.start_works = True, False
        with patch.object(pool, "_log"):
            self.assertEqual([self.pool.recover_runtime() for _ in range(6)], [False] * 6)
            self.assertEqual(self.runtime.starts, 2)
            self.pool._draining = True
            [self.pool.recover_runtime() for _ in range(3)]
        self.assertEqual(self.runtime.starts, 2)

    def test_leases_wait_for_the_first_passing_probe(self):
        self.pool.configure_isolation(self.TARGETS)
        self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("alpha"))
        self.assertEqual(self.runtime.created, [])
        self.assertEqual(self.pool.check_isolation(), {"ok": True, "code": "ok", "detail": "isolated"})
        self.assertEqual([t for _, t in self.runtime.probes], [self.TARGETS])
        self.pool.acquire("alpha")
        self.assertEqual((self.pool.health()["isolation"], self.pool.health()["status"]), ("ok", "ok"))

    def test_a_leak_is_fixed_by_the_egress_hook_and_reprobed(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.leaks = {"192.168.5.2:40999"}
        self.runtime.fix_works = self.runtime.fix_returns = True
        result = self.pool.check_isolation()
        self.assertTrue(result["ok"])
        self.assertIn("re-applied", result["detail"])
        self.assertEqual((self.runtime.egress_fixes, len(self.runtime.probes)), (1, 2))
        self.pool.acquire("alpha")

    def test_a_leak_the_hook_cannot_fix_refuses_leases(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.leaks = {"192.168.5.2:40999", "100.101.102.103:8765"}
        self.runtime.fix_returns = True  # the command ran, but the leak is still there
        result = self.pool.check_isolation()
        self.assertFalse(result["ok"])
        self.assertIn("192.168.5.2:40999", result["detail"])
        self.assertEqual((self.runtime.egress_fixes, len(self.runtime.probes)), (1, 2))
        error = self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("alpha"))
        self.assertIn("can reach", error.message)
        health = self.pool.health()
        self.assertEqual((health["status"], health["isolation"]), ("isolation_failed", "isolation_failed"))

    def test_without_a_working_hook_there_is_no_reprobe(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.leaks = {"100.101.102.103:8765"}
        result = self.pool.check_isolation()
        self.assertFalse(result["ok"])
        self.assertIn("not configured or failed", result["detail"])
        self.assertEqual((self.runtime.egress_fixes, len(self.runtime.probes)), (1, 1))

    def test_a_box_without_internet_is_fixed_by_the_egress_hook(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.egress_error = "dns_failed gaierror"
        self.runtime.fix_works = self.runtime.fix_returns = True
        result = self.pool.check_isolation()
        self.assertEqual((result["ok"], result["code"]), (True, "ok"))
        self.assertEqual((self.runtime.egress_fixes, len(self.runtime.probes)), (1, 2))
        self.pool.acquire("alpha")

    def test_a_box_without_internet_the_hook_cannot_fix_is_egress_broken(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.egress_error = "dns_timeout"
        self.runtime.fix_returns = True  # ran, but DNS is still dead
        result = self.pool.check_isolation()
        self.assertEqual((result["ok"], result["code"]), (False, "egress_broken"))
        self.assertIn("dns_timeout", result["detail"])
        self.assertEqual((self.runtime.egress_fixes, len(self.runtime.probes)), (1, 2))
        error = self.assertPoolError(503, "egress_broken", lambda: self.pool.acquire("alpha"))
        self.assertIn("cannot reach the internet", error.message)
        health = self.pool.health()
        self.assertEqual((health["status"], health["isolation"]), ("egress_broken", "egress_broken"))
        self.assertEqual(self.runtime.created, [])

    def test_a_leak_outranks_broken_egress(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.leaks = {"192.168.5.2:40999"}
        self.runtime.egress_error = "connect_failed TimeoutError"
        self.assertEqual(self.pool.check_isolation()["code"], "isolation_failed")
        self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("alpha"))

    def test_a_box_dying_under_a_lease_triggers_a_reprobe(self):
        self.pool.configure_isolation(self.TARGETS)
        self.assertTrue(self.pool.check_isolation_if_due()["ok"])
        self.assertIsNone(self.pool.check_isolation_if_due())  # fresh: not due
        self.pool.acquire("alpha")
        self.runtime.dead.add("alpha")  # e.g. the VM restarted
        self.pool.reconcile()
        self.assertTrue(self.pool.check_isolation_if_due()["ok"])
        self.assertEqual(len(self.runtime.probes), 2)

    def test_a_probe_that_cannot_run_fails_closed(self):
        self.pool.configure_isolation(self.TARGETS)
        for error in (pool.RuntimeUnavailable("docker run exited 125"), RuntimeError("boom")):
            self.runtime.probe_error = error
            self.assertFalse(self.pool.check_isolation()["ok"])
            self.assertPoolError(503, "isolation_failed", lambda: self.pool.acquire("alpha"))

    def test_a_failed_check_is_retried_every_sweep_and_heals(self):
        self.pool.configure_isolation(self.TARGETS)
        self.runtime.leaks = {"192.168.5.2:40999"}
        self.assertFalse(self.pool.check_isolation_if_due()["ok"])
        self.assertFalse(self.pool.check_isolation_if_due()["ok"])  # failing: due again at once
        self.runtime.leaks = set()  # the operator (or a VM restart's provision) fixed the firewall
        self.assertTrue(self.pool.check_isolation_if_due()["ok"])
        self.pool.acquire("alpha")

    def test_a_passing_check_is_repeated_only_after_the_interval(self):
        self.pool.configure_isolation(self.TARGETS)
        clock = [1000.0]
        with patch.object(pool.time, "monotonic", side_effect=lambda: clock[0]):
            self.assertTrue(self.pool.check_isolation_if_due()["ok"])
            clock[0] += pool.ISOLATION_CHECK_SECONDS - 1
            self.assertIsNone(self.pool.check_isolation_if_due())
            clock[0] += 2
            self.assertTrue(self.pool.check_isolation_if_due()["ok"])
        self.assertEqual(len(self.runtime.probes), 2)

    def test_the_probe_session_is_busy_so_reconcile_leaves_its_network(self):
        self.pool.configure_isolation(self.TARGETS)
        seen = []

        def probe(probe_id, targets):
            seen.append((probe_id, probe_id in self.pool._busy))
            self.runtime.networks.add(probe_id)
            self.pool.reconcile()
            self.assertIn(probe_id, self.runtime.networks)
            self.runtime.networks.discard(probe_id)
            return [], None

        with patch.object(self.runtime, "probe_isolation", side_effect=probe):
            self.assertTrue(self.pool.check_isolation()["ok"])
        self.assertRegex(seen[0][0], r"^probe-[0-9a-f]{8}$")
        self.assertTrue(seen[0][1])
        self.assertNotIn(seen[0][0], self.pool._busy)


class AdvertiseHostTests(PoolServiceTests):
    def test_ip_literals_and_localhost_are_accepted(self):
        for host in ("127.0.0.1", "100.64.0.7", "::1", "[::1]", "localhost"):
            self.assertEqual(pool.require_advertise_host(host), host)

    def test_hostname_fails_loudly(self):
        for host in ("pool.example.internal", "box", "", None):
            with self.assertRaises(pool.PoolError) as caught:
                pool.require_advertise_host(host)
            self.assertEqual(caught.exception.code, "invalid_advertise_host")
            self.assertIn("must be an IP address or localhost", caught.exception.message)

    def test_documents_refuse_a_hostname(self):
        self.pool.acquire("alpha")
        self.assertPoolError(500, "invalid_advertise_host",
                             lambda: pool.session_document(self.pool.lease("alpha"), "pool.example.internal"))
        self.assertPoolError(500, "invalid_advertise_host", lambda: self.pool.list_sessions("pool.example.internal"))


class HealthTests(PoolServiceTests):
    def test_health_ok(self):
        self.pool.acquire("alpha")
        health = self.pool.health()
        self.assertEqual(health["status"], "ok")
        self.assertEqual((health["sessions"], health["max_sessions"]), (1, 2))
        self.assertEqual(health["free_gb"], 100.0)

    def test_health_reports_low_disk_and_unavailable_runtime_without_raising(self):
        self.runtime.free_gb = 1.0
        self.assertEqual(self.pool.health()["status"], "low_disk")
        self.runtime.free_error = OSError("no such device")
        health = self.pool.health()
        self.assertEqual((health["status"], health["free_gb"]), ("unavailable", None))

    def test_format_utc(self):
        self.assertEqual(pool.format_utc(NOW), "2027-01-15T08:00:00Z")


REAL_SUBPROCESS_RUN = subprocess.run


class DockerRuntimeContractTests(unittest.TestCase):
    """The exact docker argv the wrapper builds, with subprocess.run captured."""

    def setUp(self):
        self.calls = []
        self.answers = {}

        self.kwargs = []

        def fake_run(command, **kwargs):
            self.calls.append(command)
            self.kwargs.append((command, kwargs))
            reply = self.answers.get(command[-1] if command[1:2] != ["cp"] and False else self._key(command))
            if isinstance(reply, Exception):
                raise reply
            if reply is None:
                reply = ("", "", 0)
            stdout, stderr, returncode = reply
            return subprocess.CompletedProcess(command, returncode, stdout, stderr)

        patcher = patch.object(pool.subprocess, "run", side_effect=fake_run)
        patcher.start()
        self.addCleanup(patcher.stop)

    @staticmethod
    def _key(command):
        if command[1] == "port":
            return ("port", command[-1])
        return tuple(command[1:3])

    def test_run_uses_the_command_prefix_and_captures_output(self):
        runtime = pool.DockerRuntime(("docker", "--context", "colima"))
        runtime.run("ps", "-a")
        self.assertEqual(self.calls, [["docker", "--context", "colima", "ps", "-a"]])

    def test_run_args_exact(self):
        runtime = pool.DockerRuntime(("docker", "--context", "colima"))
        self.assertEqual(
            runtime.run_args("s1", False),
            [
                "run", "--detach",
                "--name", "ocean-browser-s1",
                "--label", "agentsworld.job=ocean-browser-pool",
                "--label", "ocean.browser-pool.session=s1",
                "--network", "ocean-browser-net-s1",
                "--memory", "2g",
                "--cpus", "1.5",
                "--pids-limit", "512",
                "--cap-drop", "ALL",
                "--security-opt", "no-new-privileges",
                "--read-only",
                "--tmpfs", "/tmp",
                "--tmpfs", "/home/browser:rw,nosuid,nodev,size=256m,uid=1000,gid=1000,mode=0700",
                "--publish", "127.0.0.1::9222",
                "--publish", "127.0.0.1::6080",
                "--env", "OCEAN_BROWSER_PROFILE=/profile",
                "--env", "OCEAN_BROWSER_HEADLESS=0",
                "--env", "OCEAN_BROWSER_VNC_SECRETS=/tmp/ocean-vnc-secrets",
                "--mount", "type=volume,source=ocean-browser-profile-s1,target=/profile,readonly",
                "ocean-browser:latest",
            ],
        )
        # Every box is headful so the operator can watch it; headful=False is only recorded on the lease.
        self.assertEqual(runtime.run_args("s1", True), runtime.run_args("s1", False))
        args = runtime.run_args("s1", False)
        self.assertNotIn("--volume", args)
        self.assertFalse(any(":" in a and a.startswith("/") for prev, a in zip(args, args[1:]) if prev != "--tmpfs"))
        self.assertFalse(any("PASSWORD" in a for a in args))

    def test_module_constants(self):
        self.assertEqual(pool.DEFAULT_IMAGE, "ocean-browser:latest")
        self.assertEqual((pool.MEMORY_LIMIT, pool.CPU_LIMIT), ("2g", "1.5"))
        self.assertEqual((pool.CDP_PORT, pool.VNC_PORT), (9222, 6080))
        self.assertEqual(pool.JOB_LABEL, "agentsworld.job")
        self.assertEqual(pool.SESSION_LABEL, "ocean.browser-pool.session")
        self.assertEqual(pool.DEFAULT_MAX_SESSIONS, 20)
        self.assertEqual(pool.DEFAULT_TTL_SECONDS, 1800)
        self.assertEqual(pool.DEFAULT_MIN_FREE_GB, 30)
        self.assertEqual(pool.MIN_TOKEN_LENGTH, 16)
        self.assertEqual(pool.volume_for("s1"), "ocean-browser-profile-s1")

    def _ready_runtime(self, **kwargs):
        runtime = pool.DockerRuntime(**kwargs)
        self.answers[("volume", "create")] = ("ocean-browser-profile-s1\n", "", 0)
        self.answers[("network", "create")] = ("net123\n", "", 0)
        self.answers[("create", "--name")] = ("helper123\n", "", 0)
        self.answers[("run", "--detach")] = ("abc123\n", "", 0)
        self.answers[("port", "9222/tcp")] = ("127.0.0.1:49153\n", "", 0)
        self.answers[("port", "6080/tcp")] = ("127.0.0.1:49154\n", "", 0)
        return runtime

    def test_create_copies_seed_then_starts_container(self):
        runtime = self._ready_runtime()
        with patch.object(runtime, "_get_json", return_value=self.VERSION) as get_json, \
                patch.object(pool.secrets, "randbelow", return_value=7):
            container = runtime.create("s1", True, "/seeds/default", vnc_passwords=self.PASSWORDS)
        get_json.assert_called_once_with("http://127.0.0.1:49153/json/version")
        self.assertEqual(self.calls.pop(0)[1:3], ["volume", "ls"])  # no leftover volume to reuse
        self.assertEqual(container, pool.Container("s1", "abc123", 49153, 49154, "/devtools/browser/guid-1"))
        self.assertEqual(self.calls[0], ["docker", "volume", "create", "--label", "agentsworld.job=ocean-browser-pool",
                                         "--label", "ocean.browser-pool.session=s1", "ocean-browser-profile-s1"])
        self.assertEqual(self.calls[1], [
            "docker", "network", "create",
            "--subnet", "10.213.7.0/24",
            "--opt", f"com.docker.network.bridge.name={pool.bridge_for('ocean-browser-net-s1')}",
            "--label", "agentsworld.job=ocean-browser-pool",
            "--label", "ocean.browser-pool.session=s1",
            "ocean-browser-net-s1",
        ])
        self.assertRegex(pool.bridge_for("ocean-browser-net-" + "x" * 64), r"^obp-[0-9a-f]{11}$")
        self.assertEqual(self.calls[2], [
            "docker", "create",
            "--name", "ocean-browser-seed-s1",
            "--label", "agentsworld.job=ocean-browser-pool",
            "--label", "ocean.browser-pool.session=s1",
            "--network", "none",
            "--user", "0",
            "--cap-drop", "ALL", "--cap-add", "CHOWN", "--cap-add", "DAC_READ_SEARCH",
            "--security-opt", "no-new-privileges", "--read-only", "--pids-limit", "16",
            "--entrypoint", "chown",
            "--mount", "type=volume,source=ocean-browser-profile-s1,target=/profile",
            "ocean-browser:latest",
            "-R", "1000:1000", "/profile",
        ])
        self.assertEqual(self.calls[3], ["docker", "cp", "/seeds/default/.", "helper123:/profile"])
        self.assertEqual(self.calls[4], ["docker", "start", "--attach", "helper123"])
        self.assertEqual(self.calls[5], ["docker", "rm", "--force", "helper123"])
        self.assertEqual(self.calls[6], ["docker", *runtime.run_args("s1", True)])
        self.assertEqual(self.calls[7][:4], ["docker", "exec", "--interactive", "abc123"])

    def test_failed_seed_ownership_handoff_fails_the_launch_and_cleans_up(self):
        runtime = self._ready_runtime()
        self.answers[("start", "--attach")] = ("", "chown: failed", 1)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.create("s1", False, "/seeds/default", vnc_passwords=self.PASSWORDS)
        self.assertIn(["docker", "rm", "--force", "helper123"], self.calls)
        self.assertFalse(any(c[1:3] == ["run", "--detach"] for c in self.calls))
        self.assertEqual([c[1:4] for c in self.calls[-3:]],
                         [["rm", "--force", "ocean-browser-s1"], ["volume", "rm", "ocean-browser-profile-s1"],
                          ["network", "rm", "ocean-browser-net-s1"]])

    VERSION = {"webSocketDebuggerUrl": "ws://127.0.0.1:49153/devtools/browser/guid-1"}
    PASSWORDS = ("Ctl12345", "View6789")

    def test_vnc_secrets_travel_on_exec_stdin_never_argv(self):
        runtime = self._ready_runtime()
        with patch.object(runtime, "_get_json", return_value=self.VERSION):
            runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        execs = [(c, kw) for c, kw in self.kwargs if c[1] == "exec"]
        self.assertEqual(len(execs), 1)
        command, kwargs = execs[0]
        self.assertEqual(kwargs["input"], "Ctl12345\n__BEGIN_VIEWONLY__\nView6789\n")
        self.assertEqual(command[-1], "/tmp/ocean-vnc-secrets")
        for call in self.calls:
            self.assertFalse(any("Ctl12345" in a or "View6789" in a for a in call), call)

    def test_create_discards_the_session_when_cdp_never_answers(self):
        runtime = self._ready_runtime(ready_seconds=0)
        with patch.object(runtime, "_get_json", side_effect=ConnectionRefusedError()):
            with self.assertRaises(pool.RuntimeUnavailable) as caught:
                runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        self.assertEqual(caught.exception.message, "browser never became ready")
        self.assertEqual([c[1:4] for c in self.calls[-3:]],
                         [["rm", "--force", "abc123"], ["volume", "rm", "ocean-browser-profile-s1"],
                                 ["network", "rm", "ocean-browser-net-s1"]])

    def test_cdp_readiness_retries_until_a_browser_target_appears(self):
        runtime = pool.DockerRuntime()
        answers = [OSError("refused"), {"Browser": "x"}, ["not", "a", "dict"],
                   {"webSocketDebuggerUrl": "ws://h/devtools/page/1"},
                   {"webSocketDebuggerUrl": "ws://127.0.0.1:1/devtools/browser/abc"}]
        with patch.object(runtime, "_get_json", side_effect=answers), patch.object(pool.time, "sleep") as sleep:
            self.assertEqual(runtime._cdp_path(1), "/devtools/browser/abc")
        self.assertEqual(sleep.call_count, 4)

    def test_create_without_vnc_passwords_is_refused_before_docker(self):
        with self.assertRaises(ValueError):
            pool.DockerRuntime().create("s1", False)
        self.assertEqual(self.calls, [])

    def test_failed_create_discards_container_volume_and_network(self):
        runtime = pool.DockerRuntime()
        self.answers[("volume", "create")] = ("ocean-browser-profile-s1\n", "", 0)
        self.answers[("run", "--detach")] = ("", "docker: daemon error", 125)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        self.assertEqual(self.calls.pop(0)[1:3], ["volume", "ls"])  # no leftover volume to reuse
        self.assertEqual(self.calls[0], ["docker", "volume", "create", "--label", "agentsworld.job=ocean-browser-pool",
                                         "--label", "ocean.browser-pool.session=s1", "ocean-browser-profile-s1"])
        self.assertEqual(self.calls[1][:3], ["docker", "network", "create"])
        self.assertEqual(self.calls[2][:2], ["docker", "run"])
        tail = [c[1:4] for c in self.calls[3:]]
        self.assertEqual(tail, [["rm", "--force", "ocean-browser-s1"], ["volume", "rm", "ocean-browser-profile-s1"],
                                 ["network", "rm", "ocean-browser-net-s1"]])
        self.assertNotIn("docker: daemon error", " ".join(str(a) for c in self.calls for a in c))

    def test_network_create_retries_other_subnets(self):
        runtime = pool.DockerRuntime()
        self.answers[("network", "create")] = ("", "Pool overlaps with other one on this address space", 1)
        with patch.object(pool.secrets, "randbelow", side_effect=[3, 9] + [4] * 6):
            with self.assertRaises(pool.RuntimeUnavailable):
                runtime.create_network("s1")
        subnets = [c[c.index("--subnet") + 1] for c in self.calls]
        self.assertEqual(subnets[:2], ["10.213.3.0/24", "10.213.9.0/24"])
        self.assertEqual(len(subnets), pool.NETWORK_CREATE_ATTEMPTS)
        self.calls.clear()
        self.answers[("network", "create")] = ("net\n", "", 0)
        self.assertRegex(runtime.create_network("s1"), r"^10\.213\.\d{1,3}\.1$")
        self.assertEqual(len(self.calls), 1)

    def test_probe_runs_a_pool_style_network_and_reports_leaks_and_egress(self):
        runtime = pool.DockerRuntime(job="job-1")
        self.answers[("network", "create")] = ("net\n", "", 0)
        targets = ["192.168.5.2:40999", "100.101.102.103:8765"]
        for stdout, expected in (
                ("OPEN 192.168.5.2:40999\nOPEN 10.213.5.1:22\nOPEN elsewhere:1\njunk\nEGRESS ok\n",
                 (["192.168.5.2:40999", "10.213.5.1:22"], None)),
                ("EGRESS dns_failed gaierror\n", ([], "dns_failed gaierror")),
                ("", ([], "probe printed no egress result"))):  # a probe that died midway is not a pass
            with self.subTest(stdout=stdout):
                self.calls.clear()
                self.answers[("run", "--rm")] = (stdout, "", 0)
                with patch.object(pool.secrets, "randbelow", return_value=5):
                    self.assertEqual(runtime.probe_isolation("probe-ab12cd34", targets), expected)
        create, run, remove = self.calls
        self.assertEqual(create[create.index("--subnet") + 1], "10.213.5.0/24")
        self.assertIn(f"com.docker.network.bridge.name={pool.bridge_for('ocean-browser-net-probe-ab12cd34')}", create)
        self.assertEqual(run[:4], ["docker", "run", "--rm", "--pull"])
        for flag in ("--cap-drop", "ALL", "no-new-privileges", "--read-only", "ocean-browser-net-probe-ab12cd34",
                     "python3"):
            self.assertIn(flag, run)
        self.assertEqual(run[-4:], [pool.EGRESS_CHECK_TARGET, *targets, "10.213.5.1:22"])
        self.assertEqual(remove, ["docker", "network", "rm", "ocean-browser-net-probe-ab12cd34"])

    def test_probe_removes_its_network_when_the_probe_cannot_run(self):
        runtime = pool.DockerRuntime()
        self.answers[("network", "create")] = ("net\n", "", 0)
        self.answers[("run", "--rm")] = ("", "Unable to find image", 125)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.probe_isolation("probe-1", ["192.168.5.2:1"])
        self.assertEqual(self.calls[-1][1:3], ["network", "rm"])

    def test_probe_script_reports_open_targets_and_egress_without_the_internet(self):
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(4)
        self.addCleanup(listener.close)
        closed = socket.socket()
        closed.bind(("127.0.0.1", 0))
        closed_port = closed.getsockname()[1]
        closed.close()
        open_target = f"127.0.0.1:{listener.getsockname()[1]}"
        for egress, verdict in ((open_target, "EGRESS ok"),  # a local stand-in for the public name
                                (f"127.0.0.1:{closed_port}", "EGRESS connect_failed ConnectionRefusedError")):
            with self.subTest(egress=egress):
                result = REAL_SUBPROCESS_RUN(
                    [sys.executable, "-c", pool.PROBE_SCRIPT, egress, open_target, f"127.0.0.1:{closed_port}",
                     "not-a-target"], capture_output=True, text=True, timeout=30)
                self.assertEqual(result.stdout.splitlines(), [f"OPEN {open_target}", verdict])

    def test_a_leftover_volume_is_removed_before_launch_or_the_launch_fails(self):
        runtime = pool.DockerRuntime()
        listing = iter(["ocean-browser-profile-s1\n", ""])
        self.answers[("volume", "ls")] = None
        with patch.object(runtime, "_volume_exists", side_effect=lambda v: bool(next(listing))):
            self.answers[("network", "create")] = ("", "boom", 1)  # stop right after the volume step
            with self.assertRaises(pool.RuntimeUnavailable):
                runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        self.assertEqual(self.calls[0][1:4], ["volume", "rm", "ocean-browser-profile-s1"])
        self.assertEqual(self.calls[1][1:3], ["volume", "create"])
        self.calls.clear()
        with patch.object(runtime, "_volume_exists", return_value=True):
            with self.assertRaises(pool.RuntimeUnavailable) as caught:
                runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        self.assertIn("left over", caught.exception.message)
        self.assertFalse(any(c[1:3] == ["volume", "create"] for c in self.calls))

    def test_ensure_egress_rules_runs_the_configured_command(self):
        self.assertFalse(pool.DockerRuntime().ensure_egress_rules())
        self.assertEqual(self.calls, [])
        runtime = pool.DockerRuntime(egress_fix_command=["colima", "ssh", "--", "sudo", "fix"])
        for reply, expected in ((("", "", 0), True), (("", "", 1), False),
                                (FileNotFoundError("colima"), False),
                                (subprocess.TimeoutExpired("colima", 60), False)):
            self.answers[("ssh", "--")] = reply
            self.assertIs(runtime.ensure_egress_rules(), expected)
        self.assertEqual(list(self.calls[-1]), ["colima", "ssh", "--", "sudo", "fix"])
        self.assertEqual(self.kwargs[-1][1]["timeout"], pool.EGRESS_FIX_TIMEOUT_SECONDS)

    START, STOP = ["colima", "start", "--profile", "p"], ["colima", "stop", "--force"]

    def start_runtime(self, docker, start=0, running=1, home=None, which="/bin/docker"):
        """start_engine with scripted ``docker ps`` exit codes; returns (result, the colima verbs run)."""
        runtime = pool.DockerRuntime(start_command=self.START, stop_command=self.STOP)
        return runtime, self.start_again(runtime, docker, start, running, home, which)

    def start_again(self, runtime, docker, start=0, running=1, home=None, which="/bin/docker"):
        docker, verbs = iter(docker), []

        def run(command, **kwargs):
            if command[0] == "pgrep":
                return subprocess.CompletedProcess(command, running, "", "")
            if command[0] == "colima":
                self.assertTrue(kwargs["start_new_session"])  # the VM outlives the service
                verbs.append(command[1])
                if isinstance(start, Exception):
                    raise start
                return subprocess.CompletedProcess(command, start)
            return subprocess.CompletedProcess(command, next(docker), "", "")

        with tempfile.TemporaryDirectory() as real, patch.dict(os.environ, {"COLIMA_HOME": home or real}), \
                patch.object(pool.shutil, "which", return_value=which), \
                patch.object(pool, "ANSWER_WAIT_SECONDS", 0), \
                patch.object(pool.subprocess, "run", side_effect=run), patch.object(pool, "_log"):
            return runtime.start_engine(), verbs

    def test_start_engine_is_true_only_once_docker_answers(self):
        self.assertIsNone(pool.DockerRuntime().start_engine())
        self.assertEqual(self.start_runtime([0])[1], (True, ["start"]))

    def stamp(self):
        """A forced-stop stamp of this test's own that does not exist yet."""
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        path = Path(folder.name) / "stamp"
        patcher = patch.object(pool, "FORCE_STOP_STAMP", path)
        patcher.start()
        self.addCleanup(patcher.stop)
        return path

    def test_a_wedged_vm_is_forced_to_stop_and_started_again_once_an_hour(self):
        stamp = self.stamp()
        # colima exits 0 for a running VM whose Docker is dead
        self.assertEqual(self.start_runtime([1, 0])[1], (True, ["start", "stop", "start"]))
        self.assertEqual(self.start_runtime([1])[1], (False, ["start"]))  # a new service: launchd restarted it
        old = time.time() - pool.FORCE_STOP_SECONDS - 1
        os.utime(stamp, (old, old))
        self.assertEqual(self.start_runtime([1, 1])[1], (False, ["start", "stop", "start"]))

    def test_docker_gets_time_to_come_up_before_anything_is_forced(self):
        runtime = pool.DockerRuntime(start_command=self.START, stop_command=self.STOP)
        with patch.object(runtime, "answers", side_effect=[False, False, True]) as asked, \
                patch.object(pool.time, "sleep"):
            self.assertTrue(runtime._answers_soon())
        self.assertEqual(asked.call_count, 3)

    def test_nothing_is_forced_without_docker_a_stamp_or_while_the_installer_runs(self):
        stamp = self.stamp()
        self.assertEqual(self.start_runtime([1], which=None)[1], (False, ["start"]))
        for answers, verbs in (([False, True], ["start"]), ([False, False, True], ["start", "stop"])):
            with patch.object(pool, "_install_running", side_effect=answers):
                self.assertEqual(self.start_runtime([1])[1], (False, verbs))
            stamp.unlink(missing_ok=True)
        with patch.object(pool, "FORCE_STOP_STAMP", stamp / "missing" / "stamp"):
            self.assertEqual(self.start_runtime([1])[1], (False, ["start"]))

    def test_a_start_that_fails_or_hangs_is_reported_not_raised(self):
        for start in (1, FileNotFoundError("colima"), subprocess.TimeoutExpired("colima", 600)):
            self.stamp()
            self.assertEqual(self.start_runtime([1, 1], start=start)[1], (False, ["start", "stop", "start"]))

    def test_start_engine_runs_nothing_during_another_start_an_install_or_without_colima_home(self):
        self.assertEqual(self.start_runtime([], running=0)[1], (False, []))
        self.assertEqual(self.start_runtime([], home="/nonexistent/colima")[1], (False, []))
        with tempfile.TemporaryDirectory() as lock, patch.object(pool, "INSTALL_LOCK", Path(lock)):
            self.assertEqual(self.start_runtime([])[1], (False, []))
            old = time.time() - pool.INSTALL_LOCK_STALE_SECONDS - 1
            os.utime(lock, (old, old))  # left by a crash or power cut
            self.assertEqual(self.start_runtime([0])[1], (True, ["start"]))

    def test_failed_network_create_leaks_nothing(self):
        runtime = pool.DockerRuntime()
        self.answers[("volume", "create")] = ("ocean-browser-profile-s1\n", "", 0)
        self.answers[("network", "create")] = ("", "all predefined address pools have been fully subnetted", 1)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.create("s1", False, vnc_passwords=self.PASSWORDS)
        self.assertEqual(self.calls.pop(0)[1:3], ["volume", "ls"])  # no leftover volume to reuse
        self.assertFalse(any(c[1] in ("run", "create", "exec") for c in self.calls))
        creates = [c for c in self.calls if c[1:3] == ["network", "create"]]
        self.assertEqual(len(creates), pool.NETWORK_CREATE_ATTEMPTS)
        self.calls[1:1 + len(creates)] = [creates[0]]
        self.assertEqual([c[1:4] for c in self.calls[2:]], [["rm", "--force", "ocean-browser-s1"], ["volume", "rm", "ocean-browser-profile-s1"],
                         ["network", "rm", "ocean-browser-net-s1"]])

    def test_list_networks_returns_this_pools_sessions(self):
        runtime = pool.DockerRuntime(job="job-1")
        self.answers[("network", "ls")] = (
            "ocean-browser-net-s1\ts1\nocean-browser-net-s2\ts2\nsomething-else\ts3\nunlabelled\t\n", "", 0)
        self.assertEqual(runtime.list_networks(), ["s1", "s2"])
        self.assertIn("label=agentsworld.job=job-1", self.calls[0])
        self.assertIn("label=ocean.browser-pool.session", self.calls[0])

    def test_remove_network_succeeds_only_once_it_is_gone(self):
        runtime = pool.DockerRuntime()
        self.answers[("network", "ls")] = ("ocean-browser-net-s1\n", "", 0)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.remove_network("s1")
        self.assertEqual(self.calls[0], ["docker", "network", "rm", "ocean-browser-net-s1"])
        self.answers[("network", "ls")] = ("", "", 0)
        runtime.remove_network("s1")

    def test_missing_docker_binary_is_runtime_unavailable(self):
        runtime = pool.DockerRuntime(("docker-missing-xyz",))
        with patch.object(pool.subprocess, "run", side_effect=FileNotFoundError("docker-missing-xyz")):
            with self.assertRaises(pool.RuntimeUnavailable):
                runtime.create("s1", False, vnc_passwords=self.PASSWORDS)

    def test_remove_succeeds_only_once_volume_is_confirmed_gone(self):
        runtime = pool.DockerRuntime()
        container = pool.Container("s1", "abc123", 49153, 49154)
        self.answers[("volume", "ls")] = ("ocean-browser-profile-s1\n", "", 0)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.remove(container)
        self.assertEqual(self.calls[0], ["docker", "rm", "--force", "abc123"])
        self.assertEqual(self.calls[1], ["docker", "volume", "rm", "ocean-browser-profile-s1"])
        self.assertEqual(self.calls[2], ["docker", "network", "rm", "ocean-browser-net-s1"])
        self.assertEqual(self.calls[3][:3], ["docker", "network", "ls"])
        self.assertEqual(self.calls[4][:3], ["docker", "volume", "ls"])
        self.answers[("volume", "ls")] = ("", "", 0)
        runtime.remove(container)
        self.assertEqual(self.calls[5:], self.calls[:5])

    def test_list_containers_parses_labelled_containers(self):
        runtime = pool.DockerRuntime()
        self.answers[("ps", "--all")] = (
            "abc123\ts1\trunning\t127.0.0.1:49153->9222/tcp, 127.0.0.1:49154->6080/tcp\n"
            "def456\ts2\texited\t\n"
            "junk\n",
            "",
            0,
        )
        self.assertEqual(
            runtime.list_containers(),
            [pool.Container("s1", "abc123", 49153, 49154), pool.Container("s2", "def456", 0, 0, running=False)],
        )
        ps = self.calls[0]
        self.assertEqual(ps[:3], ["docker", "ps", "--all"])
        self.assertIn("label=ocean.browser-pool.session", ps)
        self.assertIn("label=agentsworld.job=ocean-browser-pool", ps)

    DF = "Filesystem     1024-blocks     Used Available Capacity Mounted on\noverlay          61255492 20000000  31457280      39% /\n"

    def test_disk_free_gb_measures_the_engine_disk_from_inside_a_container(self):
        runtime = pool.DockerRuntime(("docker", "--context", "colima"), job="job-1")
        self.answers[("--context", "colima")] = (self.DF, "", 0)  # _key reads argv[1:3]
        self.assertEqual(runtime.disk_free_gb(), 30.0)
        self.assertEqual(self.calls, [[
            "docker", "--context", "colima",
            "run", "--rm", "--pull", "never", "--network", "none",
            "--label", "agentsworld.job=job-1",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--pids-limit", "16",
            "--entrypoint", "df",
            "ocean-browser:latest",
            "-Pk", "/",
        ]])
        self.assertFalse(any("--mount" in c or "--volume" in c or "-v" in c for c in self.calls))

    def test_disk_free_gb_is_cached_briefly_and_failures_are_not(self):
        runtime = pool.DockerRuntime()
        self.answers[("run", "--rm")] = ("", "Cannot connect to the Docker daemon", 1)
        with self.assertRaises(pool.RuntimeUnavailable):
            runtime.disk_free_gb()
        self.answers[("run", "--rm")] = (self.DF, "", 0)
        clock = [1000.0]
        with patch.object(pool.time, "monotonic", side_effect=lambda: clock[0]):
            self.assertEqual(runtime.disk_free_gb(), 30.0)
            self.answers[("run", "--rm")] = (self.DF.replace("31457280", "1048576"), "", 0)
            clock[0] += pool.DISK_CACHE_SECONDS - 1
            self.assertEqual(runtime.disk_free_gb(), 30.0)
            clock[0] += 2
            self.assertEqual(runtime.disk_free_gb(), 1.0)
        self.assertEqual(len(self.calls), 3)

    def test_disk_free_gb_refuses_when_docker_cannot_answer_or_df_is_unreadable(self):
        for reply in (("", "Cannot connect to the Docker daemon", 1),
                      ("", "Unable to find image 'ocean-browser:latest' locally", 125),
                      ("Filesystem 1024-blocks Used Available Capacity Mounted on\n", "", 0),
                      ("garbage\n", "", 0)):
            runtime = pool.DockerRuntime()
            self.answers[("run", "--rm")] = reply
            with self.assertRaises(pool.RuntimeUnavailable):
                runtime.disk_free_gb()

class PoolHTTPTests(PoolServiceTests):
    """The lease API over a real loopback socket against the fake runtime."""

    def setUp(self):
        super().setUp()
        self.server = pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, log_requests=False)
        thread = threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.conn = self.connect()

    def connect(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.server.server_address[1], timeout=5)
        self.addCleanup(conn.close)
        return conn

    def call(self, method, path, body=None, token=TOKEN, conn=None, headers=None):
        conn = conn or self.conn
        headers = dict(headers or {})
        if token is not None:
            headers["Authorization"] = f"Bearer {token}"
        if body is not None and not isinstance(body, bytes):
            body = json.dumps(body).encode("utf-8")
        conn.request(method, path, body=body, headers=headers)
        response = conn.getresponse()
        raw = response.read()
        return response, json.loads(raw) if raw else None

    def test_every_endpoint_rejects_missing_or_wrong_token(self):
        self.pool.acquire("alpha")
        endpoints = [
            ("GET", "/health", None),
            ("POST", "/sessions", {"session_id": "beta"}),
            ("DELETE", "/sessions/alpha", None),
            ("POST", "/sessions/alpha/renew", None),
            ("GET", "/sessions", None),
            ("GET", "/nowhere", None),
        ]
        for method, path, body in endpoints:
            for headers in ({}, {"Authorization": "Bearer wrong-token-0123456789"}, {"Authorization": f"Basic {TOKEN}"}):
                with self.subTest(method=method, path=path, headers=headers):
                    response, reply = self.call(method, path, body, token=None, headers=headers)
                    self.assertEqual(response.status, 401)
                    self.assertEqual(reply["error"], "unauthorized")
                    self.assertEqual(response.getheader("WWW-Authenticate"), "Bearer")
        self.assertEqual([s for s, _, _ in self.runtime.created], ["alpha"])
        self.assertEqual(self.runtime.removed, [])
        self.assertIsNotNone(self.pool.lease("alpha"))

    def test_lease_lifecycle(self):
        response, reply = self.call("POST", "/sessions", {"session_id": "alpha", "headful": True})
        self.assertEqual(response.status, 201)
        lease = self.pool.lease("alpha")
        self.assertEqual(reply, {
            "cdp_ws_url": "ws://127.0.0.1:40001/devtools/browser/fake-alpha",
            "vnc_url": f"http://127.0.0.1:50001/vnc.html#autoconnect=1&view_only=0&password={lease.vnc_password}",
            "vnc_view_url": f"http://127.0.0.1:50001/vnc.html#autoconnect=1&view_only=1&password={lease.view_password}",
            "expires_at": pool.format_utc(NOW + pool.DEFAULT_TTL_SECONDS),
        })
        self.assertEqual(self.runtime.created, [("alpha", True, None)])
        self.now += 100
        response, reply = self.call("POST", "/sessions/alpha/renew")
        self.assertEqual(response.status, 200)
        self.assertEqual(reply, self.pool.session_document(lease, "127.0.0.1"))
        self.assertEqual(reply["expires_at"], pool.format_utc(NOW + 100 + pool.DEFAULT_TTL_SECONDS))
        response, reply = self.call("GET", "/sessions")
        listed = self.pool.list_sessions("127.0.0.1")["sessions"]
        self.assertEqual((response.status, reply), (200, {"sessions": [{"kind": "desktop", **s} for s in listed]}))
        self.assertEqual([(s["session_id"], s["headful"]) for s in reply["sessions"]], [("alpha", True)])
        response, reply = self.call("GET", "/health")
        self.assertEqual((response.status, reply), (200, {**self.pool.health(), "phone": None}))
        self.assertEqual(reply["sessions"], 1)
        response, reply = self.call("DELETE", "/sessions/alpha")
        self.assertEqual((response.status, reply["status"]), (200, "released"))
        self.assertEqual(self.runtime.removed, ["alpha"])
        response, reply = self.call("DELETE", "/sessions/alpha")
        self.assertEqual((response.status, reply["error"]), (404, "not_found"))
        response, _ = self.call("POST", "/sessions/alpha/renew")
        self.assertEqual(response.status, 404)

    def test_seed_profile_and_advertise_host(self):
        self.server.advertise_host = "::1"
        seed = str(self.seed_root / "default")
        response, reply = self.call("POST", "/sessions", {"session_id": "alpha", "seed_profile": seed})
        self.assertEqual(response.status, 201)
        self.assertEqual(reply["cdp_ws_url"], "ws://[::1]:40001/devtools/browser/fake-alpha")
        self.assertEqual(self.runtime.created, [("alpha", False, seed)])

    def test_bad_requests_never_reach_the_runtime(self):
        bad = [
            ("POST", "/sessions", b"{not json"),
            ("POST", "/sessions", b"\xff\xfe"),
            ("POST", "/sessions", b""),
            ("POST", "/sessions", b"[]"),
            ("POST", "/sessions", {}),
            ("POST", "/sessions", {"session_id": "a/b"}),
            ("POST", "/sessions", {"session_id": "x" * 65}),
            ("POST", "/sessions", {"session_id": 7}),
            ("POST", "/sessions", {"session_id": "alpha", "headful": "yes"}),
            ("POST", "/sessions", {"session_id": "alpha", "seed_profile": 7}),
            ("DELETE", "/sessions/-lead", None),
            ("DELETE", "/sessions/bad%20id", None),
            ("POST", "/sessions/a.b%2F..%2Fx/renew", None),
        ]
        for method, path, body in bad:
            with self.subTest(method=method, path=path, body=body):
                response, reply = self.call(method, path, body)
                self.assertEqual(response.status, 400)
                self.assertIn(reply["error"], {"invalid_json", "invalid_session", "invalid_headful", "invalid_seed"})
        self.assertEqual(self.runtime.created, [])
        self.assertEqual(self.pool.leases(), [])

    def test_pool_error_status_passes_through(self):
        self.runtime.free_gb = 1.0
        response, reply = self.call("POST", "/sessions", {"session_id": "alpha"})
        self.assertEqual((response.status, reply["error"]), (507, "low_disk"))
        self.runtime.free_gb = 100.0
        self.assertEqual(self.call("POST", "/sessions", {"session_id": "alpha"})[0].status, 201)
        response, reply = self.call("POST", "/sessions", {"session_id": "alpha"})
        self.assertEqual((response.status, reply["error"]), (409, "session_exists"))
        self.assertEqual(self.call("POST", "/sessions", {"session_id": "beta"})[0].status, 201)
        response, reply = self.call("POST", "/sessions", {"session_id": "gamma"})
        self.assertEqual((response.status, reply["error"]), (429, "capacity_reached"))
        self.pool.release("beta")
        response, reply = self.call("POST", "/sessions", {"session_id": "gamma", "seed_profile": str(self.root / "outside")})
        self.assertEqual((response.status, reply["error"]), (403, "seed_outside_root"))
        self.runtime.fail_create = True
        response, reply = self.call("POST", "/sessions", {"session_id": "gamma"})
        self.assertEqual((response.status, reply["error"]), (503, "runtime_unavailable"))

    def test_unknown_paths_are_404_and_wrong_methods_405(self):
        for method, path in (("GET", "/"), ("GET", "/healthz"), ("GET", "/health/x"), ("POST", "/sessions/a/b"),
                             ("GET", "/sessions/a/renew/x")):
            with self.subTest(method=method, path=path):
                response, reply = self.call(method, path)
                self.assertEqual((response.status, reply["error"]), (404, "not_found"))
        for method, path, allowed in (("POST", "/health", "GET"), ("PUT", "/sessions", "GET, POST"),
                                      ("PUT", "/sessions/alpha", "DELETE"), ("GET", "/sessions/alpha/renew", "POST"),
                                      ("PATCH", "/health", "GET"), ("OPTIONS", "/sessions", "GET, POST")):
            with self.subTest(method=method, path=path):
                response, reply = self.call(method, path)
                self.assertEqual((response.status, reply["error"]), (405, "method_not_allowed"))
                self.assertEqual(response.getheader("Allow"), allowed)
        response, reply = self.call("HEAD", "/health")
        self.assertEqual((response.status, reply), (405, None))
        self.assertEqual(self.runtime.created, [])

    def test_query_string_is_ignored(self):
        self.assertEqual(self.call("GET", "/health?verbose=1")[0].status, 200)

    def test_list_sessions_over_http_and_gateway_links(self):
        response, reply = self.call("GET", "/sessions")
        self.assertEqual((response.status, reply), (200, {"sessions": []}))
        self.call("POST", "/sessions", {"session_id": "alpha"})
        self.pool.gateway_port = 8766
        response, reply = self.call("GET", "/sessions")
        lease = self.pool.lease("alpha")
        self.assertEqual(reply["sessions"][0]["vnc_view_url"].split("#")[0],
                         f"http://127.0.0.1:8766/b/alpha/{lease.vnc_cap}/vnc/vnc.html")
        response, reply = self.call("POST", "/sessions/alpha/renew")
        self.assertEqual(reply["cdp_ws_url"],
                         f"ws://127.0.0.1:8766/b/alpha/{lease.cdp_cap}/cdp/devtools/browser/fake-alpha")

    def test_keep_alive_stays_in_sync_across_requests(self):
        self.call("GET", "/health")
        sock = self.conn.sock
        self.assertIsNotNone(sock)
        sequence = [
            ("POST", "/sessions", {"session_id": "alpha", "padding": "x" * 4096}, TOKEN, 201),
            ("POST", "/sessions", None, "wrong-token-0123456789", 401),  # a 401 with a body closes; see below
            ("POST", "/sessions", b"{broken", TOKEN, 400),
            ("PUT", "/sessions/alpha", b"ignored body", TOKEN, 405),
            ("POST", "/elsewhere", {"x": 1}, TOKEN, 404),
            ("HEAD", "/health", None, TOKEN, 405),
            ("POST", "/sessions/alpha/renew", None, TOKEN, 200),
            ("DELETE", "/sessions/alpha", None, TOKEN, 200),
            ("GET", "/health", None, TOKEN, 200),
        ]
        for method, path, body, token, status in sequence:
            with self.subTest(method=method, path=path):
                response, _ = self.call(method, path, body, token=token)
                self.assertEqual(response.status, status)
                self.assertIs(self.conn.sock, sock, "the server closed a keep-alive connection")

    def test_unauthorized_body_is_never_read_and_closes(self):
        self.conn.putrequest("POST", "/sessions")
        self.conn.putheader("Authorization", "Bearer wrong-token-0123456789")
        self.conn.putheader("Content-Length", str(pool.MAX_BODY_BYTES))  # promised, never sent
        self.conn.endheaders()
        response = self.conn.getresponse()  # answered without waiting for the body
        self.assertEqual((response.status, response.getheader("Connection")), (401, "close"))
        self.assertEqual(response.getheader("WWW-Authenticate"), "Bearer")
        self.assertEqual(self.runtime.created, [])

    def test_a_trickled_request_is_cut_at_the_read_deadline(self):
        self.server.request_read_seconds = 0.5
        sock = socket.create_connection(("127.0.0.1", self.server.server_address[1]), timeout=5)
        self.addCleanup(sock.close)
        started = time.monotonic()
        closed = False
        for byte in b"GET /health HTTP/1.1\r\nHost: x\r\n":
            try:
                sock.sendall(bytes([byte]))
            except OSError:
                closed = True
                break
            time.sleep(0.1)
            if time.monotonic() - started > 3:
                break
        if not closed:
            sock.settimeout(2)
            self.assertEqual(sock.recv(1024), b"")
        self.assertLess(time.monotonic() - started, 3)

    def test_a_cut_request_line_logs_no_traceback(self):
        self.server.request_read_seconds = 0.3
        with patch.object(self.server, "handle_error") as handle_error:
            for partial in (b"POS", b"GET /hea", b"POST /sessions HTTP/1.1\r\nContent-Length: 50\r\n\r\n{"):
                sock = socket.create_connection(("127.0.0.1", self.server.server_address[1]), timeout=5)
                self.addCleanup(sock.close)
                sock.sendall(partial)
                sock.settimeout(3)
                try:
                    while sock.recv(1024):
                        pass
                except OSError:
                    pass
            time.sleep(0.2)
        handle_error.assert_not_called()

    def test_a_request_whose_deadline_fired_is_not_acted_on(self):
        self.server.request_read_seconds = 0.3
        original = pool.PoolHandler.read_body

        def slow_read_body(handler):
            body = original(handler)
            time.sleep(0.6)  # the deadline fires after the body is in but before dispatch
            return body

        routed = threading.Event()
        original_route = pool.PoolHandler.route

        def route(handler, method):
            try:
                original_route(handler, method)
            finally:
                routed.set()

        with patch.object(pool.PoolHandler, "read_body", slow_read_body), \
                patch.object(pool.PoolHandler, "route", route), patch.object(self.server, "handle_error"):
            try:
                self.call("POST", "/sessions", {"session_id": "alpha"})
            except (OSError, http.client.HTTPException):
                pass  # the client sees the socket shut at the deadline
            self.assertTrue(routed.wait(5))
        self.assertEqual(self.runtime.created, [])  # no box launched that nobody would hear about
        self.assertIsNone(self.pool.lease("alpha"))

    def test_connections_past_the_cap_get_503_at_once(self):
        self.server.max_connections = 2
        held = [socket.create_connection(("127.0.0.1", self.server.server_address[1]), timeout=5) for _ in range(2)]
        for sock in held:
            self.addCleanup(sock.close)
        time.sleep(0.2)
        extra = socket.create_connection(("127.0.0.1", self.server.server_address[1]), timeout=5)
        self.addCleanup(extra.close)
        reply = extra.recv(4096)
        self.assertTrue(reply.startswith(b"HTTP/1.1 503 "), reply)
        self.assertIn(b'"busy"', reply)
        held[0].close()
        time.sleep(0.3)
        self.assertEqual(self.call("GET", "/health", conn=self.connect())[0].status, 200)

    def test_oversize_body_is_413_and_closes(self):
        self.conn.putrequest("POST", "/sessions")
        self.conn.putheader("Authorization", f"Bearer {TOKEN}")
        self.conn.putheader("Content-Length", str(pool.MAX_BODY_BYTES + 1))
        self.conn.endheaders()
        response = self.conn.getresponse()
        reply = json.loads(response.read())
        self.assertEqual((response.status, reply["error"]), (413, "body_too_large"))
        self.assertEqual(response.getheader("Connection"), "close")
        self.assertEqual(self.runtime.created, [])
        self.assertEqual(self.call("GET", "/health", conn=self.connect())[0].status, 200)

    def test_body_at_the_limit_is_read(self):
        body = json.dumps({"session_id": "alpha", "pad": ""}).encode("utf-8")
        body = body[:-2] + b"x" * (pool.MAX_BODY_BYTES - len(body)) + b'"}'
        self.assertEqual(len(body), pool.MAX_BODY_BYTES)
        self.assertEqual(self.call("POST", "/sessions", body)[0].status, 201)

    def test_unframed_bodies_are_400_and_close(self):
        for headers in ([("Content-Length", "abc")], [("Content-Length", "-1")], [("Content-Length", "\u00b2")],
                        [("Content-Length", "2"), ("Content-Length", "3")], [("Transfer-Encoding", "chunked")]):
            with self.subTest(headers=headers):
                conn = self.connect()
                conn.putrequest("POST", "/sessions", skip_accept_encoding=True)
                conn.putheader("Authorization", f"Bearer {TOKEN}")
                for name, value in headers:
                    conn.putheader(name, value.encode("latin-1"))
                conn.endheaders()
                response = conn.getresponse()
                response.read()
                self.assertEqual(response.status, 400)
                self.assertEqual(response.getheader("Connection"), "close")
        self.assertEqual(self.runtime.created, [])


class EntryPointTests(PoolServiceTests):
    def test_advertise_host_defaults_to_loopback_for_wildcard_binds(self):
        server = pool.PoolHTTPServer(("0.0.0.0", 0), self.pool, log_requests=False)
        self.addCleanup(server.server_close)
        self.assertEqual(server.advertise_host, "127.0.0.1")
        server = pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, "100.64.0.7", log_requests=False)
        self.addCleanup(server.server_close)
        self.assertEqual(server.advertise_host, "100.64.0.7")

    def test_a_hostname_advertise_host_is_refused_before_binding(self):
        with patch.object(pool.ThreadingHTTPServer, "__init__") as bind, self.assertRaises(pool.PoolError) as caught:
            pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, "pool.internal", log_requests=False)
        self.assertEqual(caught.exception.code, "invalid_advertise_host")
        bind.assert_not_called()

    def test_sweep_expires_idle_leases_and_survives_failures(self):
        calls = []
        stop = threading.Event()

        reconciles, checks = [], []

        class Service:
            def expire_idle(self):
                calls.append(1)
                if len(calls) == 1:
                    raise pool.RuntimeUnavailable()
                if len(calls) == 3:
                    stop.set()
                return 0

            def reconcile(self):
                reconciles.append(1)
                if len(reconciles) == 1:
                    raise RuntimeError("boom")
                return 0

            def check_isolation_if_due(self):
                checks.append(1)

            def recover_runtime(self):
                recoveries.append(len(calls))  # before this sweep's expire_idle

        recoveries = []
        with patch.object(pool, "_log"):
            pool._sweep(Service(), stop, 0.001)
        self.assertEqual(recoveries, [0, 1, 2])
        self.assertEqual(len(calls), 3)
        self.assertEqual(len(reconciles), 3)
        self.assertEqual(len(checks), 3)

    def test_sweep_reaps_a_dead_box_and_frees_its_slot(self):
        self.pool.acquire("alpha")
        self.pool.acquire("beta")
        self.runtime.dead.add("alpha")
        stop = threading.Event()
        original = self.pool.reconcile

        def reconcile_once():
            try:
                return original()
            finally:
                stop.set()

        with patch.object(self.pool, "reconcile", side_effect=reconcile_once), patch.object(pool, "_log"):
            pool._sweep(self.pool, stop, 0.001)
        self.assertIsNone(self.pool.lease("alpha"))
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.pool.acquire("gamma")  # max_sessions is 2

    def test_serve_drains_even_when_a_sweep_is_stuck(self):
        self.pool.acquire("alpha")
        server = pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, log_requests=False)
        stuck = threading.Event()

        def hung_sweep(service, stop, interval):
            stuck.set()
            time.sleep(30)  # a hung runtime

        def interrupt():
            self.assertTrue(stuck.wait(5))
            os.kill(os.getpid(), signal.SIGINT)

        threading.Thread(target=interrupt, daemon=True).start()
        started = time.monotonic()
        with patch.object(pool, "_sweep", hung_sweep), patch.object(pool, "SWEEP_JOIN_SECONDS", 0.5), \
                patch.object(pool, "_log"):
            self.assertEqual(pool.serve(server, sweep_seconds=3600), 0)
        self.assertLess(time.monotonic() - started, 5)
        self.assertEqual(self.runtime.removed, ["alpha"])

    def test_serve_drains_the_pool_on_sigint(self):
        self.pool.acquire("alpha")
        server = pool.PoolHTTPServer(("127.0.0.1", 0), self.pool, log_requests=False)
        before = signal.getsignal(signal.SIGINT)

        def interrupt():
            conn = http.client.HTTPConnection("127.0.0.1", server.server_address[1], timeout=5)
            conn.request("GET", "/health", headers={"Authorization": f"Bearer {TOKEN}"})
            conn.getresponse().read()
            conn.close()
            os.kill(os.getpid(), signal.SIGINT)

        threading.Thread(target=interrupt, daemon=True).start()
        import gateway as gateway_module
        gateway = gateway_module.start_gateway(self.pool, "127.0.0.1", 0)
        with patch.object(pool, "_log"):
            self.assertEqual(pool.serve(server, sweep_seconds=3600, gateway=gateway), 0)
        self.assertTrue(gateway.closing)
        with self.assertRaises(OSError):
            socket.create_connection(("127.0.0.1", gateway.server_address[1]), timeout=1).close()
        self.assertEqual(self.runtime.removed, ["alpha"])
        self.assertEqual(self.pool.health()["status"], "draining")
        self.assertIs(signal.getsignal(signal.SIGINT), before)

    def run_main(self, argv, env=None):
        captured = {}

        def fake_serve(server, sweep_seconds=60, gateway=None):
            captured["server"] = server
            captured["gateway"] = gateway
            if gateway is not None:
                gateway.shutdown()
                gateway.server_close()
            server.server_close()
            return 0

        environ = {"OCEAN_BROWSER_POOL_TOKEN": TOKEN, "OCEAN_BROWSER_POOL_SEED_ROOT": str(self.seed_root),
                   "OCEAN_BROWSER_POOL_GATEWAY_PORT": "0"}
        environ.update(env or {})
        with patch.dict(os.environ, environ, clear=True), \
                patch.object(pool, "DockerRuntime", return_value=self.runtime) as runtime_cls, \
                patch.object(pool, "serve", side_effect=fake_serve), patch.object(pool, "_log"):
            status = pool.main(argv)
        self.captured_gateway = captured.get("gateway")
        return status, captured.get("server"), runtime_cls

    def test_main_binds_reconciles_and_serves(self):
        orphan = pool.Container("orphan", "cid-orphan", 40000, 50000)
        servers, bound = [], []
        real_init = pool.PoolHTTPServer.__init__

        def track(server, *args, **kwargs):
            real_init(server, *args, **kwargs)
            servers.append(server)

        def list_containers():
            bound.append([s.socket.fileno() >= 0 for s in servers])
            return [orphan]

        with patch.object(self.runtime, "list_containers", side_effect=list_containers), \
                patch.object(pool.PoolHTTPServer, "__init__", track):
            status, server, runtime_cls = self.run_main(
                ["--port", "0", "--docker", "docker --context colima", "--max-sessions", "3", "--image", "img:1"],
                {"AGENTSWORLD_JOB": "job-7", "OCEAN_BROWSER_POOL_ADVERTISE_HOST": "127.0.0.1"},
            )
        self.assertEqual(status, 0)
        self.assertEqual(bound, [[True]], "the socket must be bound before Docker is touched")
        self.assertEqual(self.runtime.removed, ["orphan"])
        runtime_cls.assert_called_once_with(["docker", "--context", "colima"], image="img:1", job="job-7",
                                            egress_fix_command=[], start_command=[], stop_command=[])
        self.assertEqual((server.service.max_sessions, server.advertise_host), (3, "127.0.0.1"))
        self.assertEqual(server.server_address[0], "127.0.0.1")
        gateway = self.captured_gateway
        self.assertEqual(gateway.server_address[0], "127.0.0.1")
        self.assertEqual(server.service.gateway_port, gateway.server_address[1])

    def test_main_proves_isolation_before_leasing_and_closes_its_canaries(self):
        with patch.object(pool, "primary_ipv4", return_value=None):
            status, server, _ = self.run_main(["--port", "0", "--advertise-host", "127.0.0.1"])
        self.assertEqual(status, 0)
        (_, targets), = self.runtime.probes
        self.assertEqual(len(targets), 1)
        host, _, port = targets[0].rpartition(":")
        self.assertEqual(host, "192.168.5.2")
        with self.assertRaises(OSError):  # the canary is closed once serve returns
            socket.create_connection(("127.0.0.1", int(port)), timeout=1).close()
        self.assertEqual(server.service.health()["isolation"], "ok")

    def test_main_fails_closed_when_isolation_cannot_be_proved(self):
        self.runtime.probe_error = pool.RuntimeUnavailable("no image")
        status, server, _ = self.run_main(["--port", "0"])
        self.assertEqual(status, 0)  # it serves, so health shows why, but leases are refused
        self.assertPoolError(503, "isolation_failed", lambda: server.service.acquire("alpha"))

    def test_isolation_targets_cover_the_tailnet_and_lan_paths(self):
        class Server:
            advertise_host = "100.101.102.103"
            server_address = ("100.101.102.103", 8765)

        class Gateway:
            server_address = ("100.101.102.103", 8766)

        opened = []

        def fake_canary(host):
            sock = socket.socket()
            sock.bind(("127.0.0.1", 0))
            opened.append(host)
            self.addCleanup(sock.close)
            return sock

        with patch.object(pool, "open_canary", side_effect=fake_canary), \
                patch.object(pool, "primary_ipv4", return_value="192.168.1.20"):
            targets, canaries = pool.isolation_targets(Server(), Gateway())
        self.assertEqual(opened, ["127.0.0.1", "192.168.1.20"])
        self.assertEqual([t.rpartition(":")[0] for t in targets],
                         ["192.168.5.2", "100.101.102.103", "100.101.102.103", "192.168.1.20"])
        self.assertEqual(targets[1:3], ["100.101.102.103:8765", "100.101.102.103:8766"])
        self.assertEqual(len(canaries), 2)
        with patch.object(pool, "open_canary", side_effect=fake_canary), \
                patch.object(pool, "primary_ipv4", return_value="8.8.4.4"):  # public: not probed
            targets, _ = pool.isolation_targets(Server(), None)
        self.assertEqual(len(targets), 2)

    def test_main_keeps_the_token_out_of_child_environments(self):
        seen = {}

        def remember(*args, **kwargs):
            seen["token_in_env"] = "OCEAN_BROWSER_POOL_TOKEN" in os.environ
            return []

        with patch.object(self.runtime, "list_containers", side_effect=remember):
            status, server, _ = self.run_main(["--port", "0", "--no-isolation-check"])
        self.assertEqual((status, seen["token_in_env"]), (0, False))
        server.service.authorize(f"Bearer {TOKEN}")  # the service still has it

    def test_main_without_a_gateway_keeps_direct_links(self):
        status, server, _ = self.run_main(["--port", "0", "--no-gateway", "--no-isolation-check"])
        self.assertEqual(status, 0)
        self.assertIsNone(self.captured_gateway)
        self.assertIsNone(server.service.gateway_port)

    def test_main_refuses_a_hostname_advertise_or_gateway_host(self):
        for argv in (["--port", "0", "--advertise-host", "pool.lan"], ["--port", "0", "--gateway-host", "pool.lan"]):
            with self.subTest(argv=argv), patch("sys.stderr"), self.assertRaises(SystemExit) as caught:
                self.run_main(argv)
            self.assertEqual(caught.exception.code, 2)
        self.assertEqual(self.runtime.created, [])

    def test_main_exits_1_and_closes_the_gateway_when_the_runtime_is_unreachable(self):
        closed = []
        import gateway as gateway_module
        real_close = gateway_module.GatewayServer.server_close

        def track(server):
            closed.append(server.server_address[1])
            real_close(server)

        with patch.object(self.runtime, "list_containers", side_effect=pool.RuntimeUnavailable()), \
                patch.object(gateway_module.GatewayServer, "server_close", track):
            status, server, _ = self.run_main(["--port", "0"])
        self.assertEqual((status, server, len(closed)), (1, None, 1))

    def test_main_exits_1_when_the_runtime_is_unreachable(self):
        with patch.object(self.runtime, "list_containers", side_effect=pool.RuntimeUnavailable()):
            status, server, _ = self.run_main(["--port", "0"])
        self.assertEqual((status, server), (1, None))

    def test_main_starts_a_stopped_runtime_and_serves(self):
        self.runtime.down = True
        status, server, runtime_cls = self.run_main(["--port", "0", "--runtime-start-command", "colima start --mount none",
                                                    "--runtime-stop-command", "colima stop --force"])
        self.assertEqual((status, self.runtime.starts), (0, 1))
        self.assertIsNotNone(server)
        self.assertEqual(runtime_cls.call_args.kwargs["start_command"], ["colima", "start", "--mount", "none"])
        self.assertEqual(runtime_cls.call_args.kwargs["stop_command"], ["colima", "stop", "--force"])

    def test_main_does_not_start_a_runtime_that_answers_when_a_removal_fails(self):
        with patch.object(pool.PoolService, "reconcile", side_effect=pool.RuntimeUnavailable("stuck volume")):
            self.assertEqual(self.run_main(["--port", "0"])[:2], (1, None))
        self.assertEqual(self.runtime.starts, 0)

    def test_main_exits_1_when_the_runtime_cannot_be_started(self):
        self.runtime.down, self.runtime.start_works = True, False
        self.assertEqual(self.run_main(["--port", "0"])[:2], (1, None))
        self.assertEqual(self.runtime.starts, 1)

    def test_main_requires_a_valid_token(self):
        for env in ({"OCEAN_BROWSER_POOL_TOKEN": ""}, {"OCEAN_BROWSER_POOL_TOKEN": "short"}):
            with self.subTest(env=env), patch("sys.stderr"), self.assertRaises(SystemExit) as caught:
                self.run_main(["--port", "0"], env)
            self.assertEqual(caught.exception.code, 2)
        self.assertEqual(self.runtime.created, [])


if __name__ == "__main__":
    unittest.main()
