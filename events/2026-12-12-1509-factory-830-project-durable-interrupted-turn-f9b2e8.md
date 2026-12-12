# Durable terminal turn projection (#830)

- date: 2026-12-12
- time: 15:09 UTC
- worktree: factory/830-project-durable-interrupted-turn-f9b2e8
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon

Session enrichment merges the latest durable terminal request into the bounded,
deduplicated finished-request projection and restores terminal session state when
the boot-local registry has no match. Turn reads retain the marker's request id,
start/finish times and exact prompt. The accepted-user checkpoint selects the
transcript turn to replace; pre-transcript admissions append exactly one turn.
Interrupted turns fail with fixed `daemon_restarted` context. Markerless history,
completed turns and active successor authority retain their behavior.

Validation (from `platform/ocean-os`, locked default features, two Cargo jobs,
debug info/incremental disabled, build/cache/temp paths under `.factory-scratch`):

- `cargo test --locked -p ocean-daemon --bin ocean-daemon turns_from_detail`:
  5 passed, including stable identity/time, checkpoint replacement, pre-transcript
  admission, terminal statuses, markerless history and unfinished successors.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon durable_session_detail`:
  2 passed, including empty-registry recovery, idempotent persisted recovery,
  completed/markerless storage, finished-ID deduplication/retention, live authority
  and stale completion protection for successor admissions.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon session_detail_splits_live_from_finished_and_exposes_steering`:
  1 passed.
- `cargo fmt --check -p ocean-daemon`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon`: passed with existing
  warnings outside changed lines.

No dependency, schema, workflow, live provider, deployment or container changes.
