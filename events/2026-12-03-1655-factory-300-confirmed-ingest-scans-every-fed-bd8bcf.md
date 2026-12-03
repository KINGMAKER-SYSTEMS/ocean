# Confirmed ingest ordering baseline is an index seek

- worktree: `factory/300-confirmed-ingest-scans-every-fed-bd8bcf`
- date: 2026-12-03
- time: 16:55 EST
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: fix
- area: `platform/ocean-os/crates/ocean-store`
- issue: #300

## Change

`migrate()` now creates
`idx_federated_events_room_local_seq ON federated_events(room_id, local_seq)`.
`ingest_confirmed_event` finds the room's ordering baseline with
`SELECT global_sequence ... ORDER BY local_seq DESC LIMIT 1`, once per
confirmed event. Nothing was ordered by `local_seq`, so SQLite visited every
index row of the room, fetched each table row and sorted: cost linear in room
history, inside an IMMEDIATE transaction under the daemon's single rooms mutex.
`local_seq` is a real INTEGER column, so this touches no canonical-decimal
TEXT ordering rule. The query itself is unchanged; the schema change alone
makes it a single descending index seek. Existing databases gain the index on
their next open (`CREATE INDEX IF NOT EXISTS` inside `migrate`).

## Validation

Commands run from `platform/ocean-os/`:

- `cargo test --locked -p ocean-store` — 324 passed.
- `cargo clippy --locked -p ocean-store --all-targets -- -D warnings` — passed.
- `rustfmt --edition 2021 --check crates/ocean-store/src/lib.rs` and
  `git diff --check` — passed.

New tests in `crates/ocean-store/src/lib.rs`:

- `migrate_creates_federated_events_room_local_seq_index` — the index exists
  after `migrate`.
- `ingest_ordering_baseline_uses_the_room_local_seq_index` — `EXPLAIN QUERY
  PLAN` for the exact ingest statement reports the index and no temp B-tree.
- `reopening_an_existing_db_adds_the_room_local_seq_index` — a pre-index
  database is upgraded on reopen, its rows are covered, and a second `migrate`
  is a no-op.

With the index removed from the DDL, the three index tests fail as intended
(plan: `search federated_events using index idx_federated_events_global` plus
`use temp b-tree for order by`).

Factory owns commits and publication; changes and this entry remain local.
