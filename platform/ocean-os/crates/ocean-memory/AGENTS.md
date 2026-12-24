# ocean-memory — Scoped Durable Memory

## Purpose

Own typed provenance-bearing SQLite memory, operator, project and admitted Room
partitions, schema compatibility, and ingest adapters.

## Ownership

- Scope: `crates/ocean-memory/`; parent contracts: `../../AGENTS.md` and
  `../AGENTS.md`.
- `src/lib.rs` owns memory vocabulary, scoped store authority and migration.
- `src/lifecycle.rs` owns scoped text retention, recall projections and
  explicit-ID edits.
- `src/ingest.rs` owns existing evidence-to-memory ingestion.
- `src/bin/ocean-memory-rollback.rs` owns the explicit offline legacy rollback
  command; it is not a daemon startup or installation hook.

## Local Contracts

- Legacy `MemoryStore` APIs operate only in `operator:v1`. Operator IDs remain
  globally unique across owners; Room logical IDs are namespaced by partition
  and owner. Every read, list, count, search, write and delete retains that scope.
- The runtime binds the project partition using the registered project UUID.
  Project, operator and Room partitions each have their own owner-scoped
  sequence. The offline rollback archives both project and Room rows.
- A Room partition is minted only from typed `RoomMemoryAdmission` evidence,
  with exact UTF-8 byte-length key encoding and the fixed shared Room owner.
  Opaque scopes expose no caller-selected partition or Room setter. Disabled
  scope refuses all operations without mutation.
- Migration preserves operator rows, existing Room rows and monotonic sequence
  state across reopen. Ambiguous operator IDs fail closed before rebuilding;
  no error may silently merge or discard memories.
- A binary-only downgrade to a pre-partition memory implementation is unsafe:
  its unscoped queries can expose Room rows. `prepare_legacy_rollback` archives
  non-operator rows and restores the old single-ID schema transactionally;
  upgrading rehydrates the archive. The command requires `--offline-confirm`,
  an absolute existing regular database file, and every database user stopped.
- `SCHEMA_VERSION` is `user_version` of `memory.sqlite`. Raise it only when an
  older Ocean cannot read the data, because that Ocean then refuses to start.
- Edits compare the expected revision under an immediate transaction. Legacy
  live rows start at revision 1. Edit revisions and the latest operation's
  session UUID and time live in one metadata row per edited fact. Retention
  records the originating session UUID in claim history. Edits preserve the
  original sequence. Invalidation hides a fact, and forget clears its stored
  text, evidence and history while preserving a tombstone and latest metadata.
  A forgotten fact may still appear in previous transcripts or backups.
- Explicit text retention and updates refuse recognizable raw credentials,
  including common token formats, labeled values and private key material.
  Free text can contain unlabeled secrets, and memory writes are distinct from
  normal session transcript persistence.
  New tool-facing facts are limited to 4,000 characters. Recall returns
  bounded text and identifiers without including stored audit metadata.

## Work Guidance

- Preserve ordinary operator-memory behavior and existing ingest vocabulary.
- Use isolated temporary databases for migration and rollback fixtures. Never
  run fixture commands or the offline utility against an operator database.
- Keep cross-room, owner, disabled-scope, reopen and rollback fixtures with the
  persistence implementation; schema changes require their regression proof.

## Verification

- `cargo test -p ocean-memory --locked`
- Page bounds and claim status text conversion can be checked directly with
  the `clamp_page_limit` and `trust_` test filters.
- Fact text validation boundaries: `cargo test -p ocean-memory --locked validate_text`
- `cargo clippy -p ocean-memory --all-targets --locked -- -D warnings`
- `cargo check --workspace --tests --locked` for dependent consumers.

## Child devlog Index

No child boundaries defined within `ocean-memory/` at this time.
