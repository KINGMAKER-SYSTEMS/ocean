# ocean-observatory — Observatory Schema, Store, and Auth

## Purpose

Own the metadata-only Observatory event schema, the SQLite/WAL durable store
(`observatory.db`), cursor semantics, retention, scoped observer auth, and the
extension admission/binding library governed by the Gate 1 implementation
manifest (`docs/specs/2026-07-17-observatory-gate1-implementation-manifest.md`).

## Ownership

- **Scope:** `crates/ocean-observatory/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** daemon event adapters, HTTP routes, or the SSE tail
  (`ocean-daemon`), and Surface rendering

## Local Contracts

- The store schema is versioned by `PRAGMA user_version`
  (`STORE_SCHEMA_VERSION`, `src/migration.rs`). Every schema change is a new
  numbered step appended to `migrate`: it runs in its own `BEGIN IMMEDIATE`
  transaction, re-reads the version under the write lock, and bumps it in the
  same transaction. Never edit a shipped step, never change the shape outside
  `migrate`, and never make `open` depend on a table shape a step has not
  created. A database newer than the build is refused
  (`StoreError::UnsupportedSchema`), not guessed at.
- A migration preserves every event, node, edge, watermark, and archive row.
  Adding a constraint or `NOT NULL` column means SQLite's rebuild procedure:
  `foreign_keys` off outside the transaction, create `*_new`, copy, drop,
  rename, `pragma_foreign_key_check` must be empty, commit, `foreign_keys`
  back on. New columns are backfilled from `envelope_json`; a value no record
  holds is NULL or an explicit sentinel, never invented.
- The write path (`append_event`) populates every column in the same
  transaction as the event: event `kind`/`producer_id`/`visibility`/
  `schema_version`/`created_at`, node `last_cursor` on every event and
  `finished_at` exactly while the phase is terminal.
- No foreign key may reference `observatory_events`: a node outlives its early
  events, and watermarks outlive all of them. The v2 deviations from
  manifest §4.1 (and why) are documented on `SCHEMA_V2` and in the Task 9
  review doc's "F2 migration (2026-09-25)" section.
- Only a row with a `turn_id` can be unfinished (`UNFINISHED` in
  `src/store.rs`). Nothing ever ends the daemon's own row, or that of a chat
  which an older version stored as `admitted`: they hold no history back, the
  restart sweep does not get them, and a snapshot reports them as `finished`.
- Retention never crosses the `first_cursor` of an unfinished turn; a NULL
  `first_cursor` on such a row blocks pruning. Every other row leaves once its
  last event is pruned, the edge to it first.
- Age retention lazily scans only `cursor`/`created_at` through the prunable
  ceiling and stops at the first fresh or invalid timestamp; it never decodes
  event envelopes or collects the retained tail.
- Appends must not wait for long. Retention works in batches, each its own
  transaction with the connection free in between; snapshots and the size
  measurement use the second, read-only connection; a checkpoint that meets an
  open read gives up until the next pass. Everything that writes or
  checkpoints stays on the first connection.
- `compact` is the only `VACUUM`: once per file, to turn on `auto_vacuum`, if
  the disk has room for two copies of the live pages. Appends wait while it
  runs, so the daemon calls it at startup, before any turn. From then on every
  commit gives back the pages it freed; the file gets shorter at the next
  checkpoint. `open` does not change the mode.
- On Unix, secret and token files are published by write → `sync_all` → link/rename
  → fsync of the parent directory; a new entry is not durable without the
  last step. Token claims need `expires_at > issued_at`.
- Windows credential files use `src/auth_windows.rs`, also shared with daemon
  operator-key storage and provider auth-file temporary creation. These callers
  share only file custody, not the Observatory store or policy. Creation installs a protected DACL granting only the
  process user full access; handle checks refuse other owners, inherited/broad
  ACLs, reparse points, directories and multiple links without repairing them.
  Publication flushes and closes the temporary file before a same-volume
  write-through move (no replacement for secret creation; replacement for token
  rotation). This is not a claim of Unix directory-fsync or power-loss parity.
- `envelope_json` is the replay/tail source of truth; the scalar columns are
  indexes over it, not a second copy the routes read.
- Replay validates its retention boundary and reads the page under one
  database lock. Replay cursors are exclusive: equality with the last-pruned
  boundary resumes at the retained tail; only a cursor below it crosses a gap.
  Snapshot cursor validation, retention boundary, projection watermark, and
  projected rows come from one read transaction; callers must use the returned
  projection watermark for successful response headers.

## Work Guidance

Test every migration step against a database written by hand with the old
schema (see `tests/migration.rs`), including idempotency and retention after
migrating. Route wire shapes live in `ocean-daemon` and the `snapshot` module;
a schema change must not change them.

## Verification

- `cargo test -p ocean-observatory binding::` covers single-use bindings,
  revocation, and expiry during consumption, explicit eviction, and issuance.
- `cargo test -p ocean-observatory cursor` covers decimal parsing, JSON strings,
  saturating successors, and monotonic validation.
- `cargo test -p ocean-observatory`
- `cargo clippy -p ocean-observatory --all-targets -- -D warnings`
- `cargo test --locked -p ocean-observatory auth` on native Windows exercises
  ACL rejection, nontruncating creation, publication and token rotation.
- `cargo test -p ocean-daemon observatory` for the route and adapter seams

## Child devlog Index

No child boundaries defined.
