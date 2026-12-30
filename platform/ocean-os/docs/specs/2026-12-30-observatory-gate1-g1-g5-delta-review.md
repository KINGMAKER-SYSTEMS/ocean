# Ocean Observatory — Gate 1 G1–G5 Delta Review

**Date:** 2026-12-30
**Target:** `main` @ `653d51d21`
**Scope:** the narrow delta review that
[`2026-07-20-observatory-gate1-task9-independent-review.md`](2026-07-20-observatory-gate1-task9-independent-review.md)
("Production-rollout recommendations" item 1) requires before the ROADMAP
Observatory gate may close. Each of the five gating findings G1–G5 is re-checked
against current source: where the repair lives, which test pins it, and whether
that test passes.
**Method:** read-only re-check of the cited code; each pinning test was run.
No code was changed by this review. Line numbers are for the target commit.
**Not in scope:** the non-gating findings F1–F12 except where a repair of G1–G5
depends on them. F7 (issue #2787) and F8 (issue #2794) are in flight and were
not examined.

## Verdict

| Finding | Verdict | Repair | Pinning test |
|---|---|---|---|
| G1 snapshot is point-in-time | **PASS** | `ocean-observatory/src/store.rs:370-440` | `snapshot_is_point_in_time_and_tail_from_its_watermark_is_disjoint` |
| G2 replay wire shape (§7.3) | **PASS** | `ocean-observatory/src/snapshot.rs:254-290`, `ocean-daemon/src/observatory.rs:871-888` | `replay_pages_events_with_continuation` |
| G3 retention enforced, §4.2 cutoff | **PASS** | `store.rs:333-345`, `store.rs:516-525`, `observatory.rs:177-196`, `main.rs:1518` | `retention_prunes_old_events_but_keeps_a_live_executions_history`, `scheduled_retention_prunes_and_stops_on_shutdown` |
| G4 restart-safe cursor seed | **PASS** | `store.rs:115,119`, `store.rs:472-480` | `reopen_after_full_prune_continues_the_cursor` |
| G5 401 headers and body (§7.4/§7.1) | **PASS** | `ocean-daemon/src/observatory_auth.rs:109-180` | `observatory_auth_rejects_every_credential_failure_as_401` |

**Overall: PASS. No remaining gap in G1–G5.** The ROADMAP gate condition "G1–G5
must land and pass delta review" is met. Three observations that are not gaps
in G1–G5 are listed at the end; none blocks the gate on its own terms.

## Commands run

```
cargo test --locked -p ocean-observatory --test store
  -> 28 passed; 0 failed
cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory:: observatory_auth::
  -> 32 passed; 0 failed
```

## G1 — `snapshot_at` is a point-in-time projection — PASS

- **Original defect:** watermark read outside the DB lock; current rows labelled
  with an older `at`; snapshot + tail double-applied events.
- **Repair:** `ObservatoryStore::snapshot_at` (`store.rs:370`) opens one read
  transaction on the reader connection (`store.rs:372`) and reads the watermark
  inside it (`store.rs:373`), then reads the retention boundary, nodes, edges
  and earliest cursor from the same transaction. The Gate-1 option chosen is the
  second one the review offered: an `at` that is not the current watermark is
  refused rather than mislabelled — `RetentionBoundaryCrossed` at or below the
  boundary, `FutureCursor` above the watermark, `HistoricalSnapshot` for any
  earlier cursor (`store.rs:399`). The route turns `HistoricalSnapshot` into
  409 `snapshot_not_historical` (`ocean-daemon/src/observatory.rs:376-382`).
- **Tests:**
  - `ocean-observatory/tests/store.rs:528`
    `snapshot_is_point_in_time_and_tail_from_its_watermark_is_disjoint` — the
    snapshot at watermark 2 holds only that state, the tail after it holds only
    the later event, `at=2` is refused as `HistoricalSnapshot` once the log is at
    3, and `at=3` succeeds. This is the snapshot-plus-tail equivalence test the
    original review found missing.
  - `ocean-daemon/src/observatory.rs:1240` `snapshot_refuses_a_historical_cursor`
    — `?at=1` answers 409 `snapshot_not_historical`, `?at=2` (current) answers 200.
  - `ocean-observatory/tests/store.rs:355` `a_snapshot_never_names_a_cursor_past_the_latest`.
- **Command:** `cargo test --locked -p ocean-observatory --test store snapshot` and
  `cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory::tests::snapshot`.

## G2 — replay wire shape matches manifest §7.3 — PASS

- **Original defect:** `ReplayEvent` carried six fields; `recorded_at`,
  `truth`, `producer`, `topology`, `correlation`, `visibility` were missing.
- **Repair:** `ReplayEvent` (`ocean-observatory/src/snapshot.rs:254-290`) now
  has all twelve §7.3 fields, and the daemon mapping
  (`ocean-daemon/src/observatory.rs:871-888`) fills each from the stored
  envelope (`truth`, `producer`, `topology`, `correlation`, `visibility` are
  copied, not defaulted).
- **Test:** `ocean-daemon/src/observatory.rs:1418`
  `replay_pages_events_with_continuation` asserts each of the twelve field
  names is present and that the object has exactly 12 keys. The type round trip
  is pinned by `test_replay_page_round_trip` (`snapshot.rs:408`).
- **Command:** `cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory::tests::replay_pages_events_with_continuation`.
- **Note on the keepalive text:** the original G2 asked to reconcile a "30 s"
  keepalive statement with the implemented 3 s. The implementation is 3 s
  (`ocean-daemon/src/bus.rs:56`, used at `observatory.rs:660`); this review found
  no "30 s" keepalive statement in manifest §7.2, which shows only a heartbeat
  comment (manifest line 1463). Nothing remains to reconcile there.

## G3 + G4 — retention enforced with the §4.2 cutoff; cursor seeded from every durable record — PASS

Checked together, as required: G3 makes retention run, which is what activates
the G4 hazard.

### G3

- **Scheduled at runtime:** `run_retention` (`ocean-daemon/src/observatory.rs:177`)
  runs `apply_retention` through `tokio::task::spawn_blocking` (`:189`), first
  after 60 s then hourly (`RETENTION_FIRST_DELAY`, `RETENTION_INTERVAL`,
  `:140-142`). It is spawned from the daemon at `ocean-daemon/src/main.rs:1518`,
  next to `run_checkpoints` (`main.rs:1519`, `observatory.rs:150`, `spawn_blocking`
  at `:160`), so `apply_retention` now has a production call site.
- **Cutoff is the §4.2 minimum non-terminal cursor:** both pruning rules
  (`prune_aged`, `store.rs:527`, and `prune_oversized`, `store.rs:556`) are
  bounded by `prunable_through` (`store.rs:516-525`), which is
  `MIN(first_cursor)` over unfinished turns minus one, with no ceiling when none
  is unfinished. This is the manifest's `nonterminal_min_cursor - 1` rule
  (manifest §4.2, lines 925-935). One stuck `running` turn no longer blocks
  pruning of everything older than it, and its own history is never pruned.
- **Real database size:** the size bound measures live pages
  (`live_bytes`, `store.rs:486`; `log_is_oversized`, `store.rs:498`), not
  summed envelope lengths.
- **Tests:**
  - `ocean-observatory/tests/store.rs:128`
    `retention_prunes_old_events_but_keeps_a_live_executions_history` — five
    events, a live turn starting at cursor 3: exactly the two earlier events
    are pruned, the boundary is 2, the live turn's history and later events stay.
  - `tests/store.rs:499` `retention_enforces_the_size_bound_from_real_db_size`
    and `tests/store.rs:570` `a_pass_after_the_size_prune_does_not_prune_again`.
  - `ocean-daemon/src/observatory.rs:1102`
    `scheduled_retention_prunes_and_stops_on_shutdown` — the loop prunes an old
    event after the first delay and stops on cancel.
  - `observatory.rs:1067` `scheduled_checkpoints_truncate_the_wal_and_stop_on_shutdown`.

### G4

- **Seed:** `ObservatoryStore::open` seeds `current_cursor` from
  `last_cursor` (`store.rs:115,119`), which is
  `MAX(MAX(observatory_events.cursor), MAX(watermarks.cursor))`
  (`store.rs:472-480`). The `watermarks` table holds `retention_boundary`, so a
  log pruned empty still seeds from its boundary. The same function labels
  `snapshot_at` (`store.rs:373`), so the two cannot disagree.
- **Test:** `ocean-observatory/tests/store.rs:463`
  `reopen_after_full_prune_continues_the_cursor` — three finished 30-day-old
  events are appended and all three are pruned (`apply_retention() == 3`, log
  empty); after reopen `latest_cursor()` is 3 and the next append returns 4, not 1.
- **Commands:**
  `cargo test --locked -p ocean-observatory --test store retention`,
  `cargo test --locked -p ocean-observatory --test store reopen_after_full_prune`,
  `cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory::tests::scheduled_`.

## G5 — 401 rejections carry the §7.4 headers and §7.1 body — PASS

- **Original defect:** the rejection was a bare `StatusCode`.
- **Repair:** `ObservatoryAuth::Rejection` is `ObservatoryUnauthorized`
  (`ocean-daemon/src/observatory_auth.rs:109,138-180`). Its `IntoResponse`
  (`:168`) calls `observatory::error_response` with status 401, the §7.4 header
  set from `observatory_headers(cursor, instance)`, and the §7.1
  `{error, message, http_status}` body (`"unauthorized"`, `"Missing or invalid
  observer token"`). `for_request` (`:143`) takes the cursor and instance from
  `ObservatoryServices`, falling back to cursor 0 and the auth state's instance
  id when the services are not mounted. A token of any non-summary scope gets the
  same 401 (F3).
- **Tests:**
  - `observatory_auth.rs:310` `observatory_auth_rejects_every_credential_failure_as_401`
    runs every failure case (malformed cookie, non-Bearer header, missing
    credential, wrong-instance token) through `assert_unauthorized_response`
    (`:239`), which asserts the 401 status, the exact
    `no-store, no-cache, must-revalidate, private` cache header, the
    `x-observatory-*` headers and the exact body.
  - `observatory_auth.rs:281` `observatory_auth_rejects_non_summary_scopes_as_401`.
  - `ocean-daemon/src/observatory.rs:1197` `routes_require_observer_auth` checks
    the same headers on every route through the router.
  - `events/2026-10-22-2245-os-536-observatory-g5-extractor.md` records the
    extractor-level test as landed.
- **Command:** `cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory_auth:: observatory::tests::routes_require_observer_auth`.

## Observations (not gaps in G1–G5)

1. **Legacy unfinished rows hold pruning.** `prunable_through` uses
   `COALESCE(first_cursor,0)`, so a turn stored before `first_cursor` existed
   blocks pruning until the restart sweep closes it. This is deliberate
   (comment at `store.rs:511-515`) and fail-safe; it is not the original G3 defect.
2. **Historical snapshots are refused, not served.** G1 took the "pin Gate 1
   semantics" repair. A Surface renderer must take the current snapshot and tail
   from its watermark. Serving `at=<old>` would need the §4.1 per-node cursors
   and a new decision.
3. **Other findings are outside this review.** The 2026-07-20 non-gating items
   and the admission-wiring gate conditions keep their own status. F7 and F8 are
   tracked by #2787 and #2794. The snapshot `capabilities` omission flagged
   in the original review was not re-examined here.
