# Preserve durable artifact creation order on recovery

- date: 2026-12-03
- time: 12:54 local
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/517-persist-exact-session-tool-artif-081673
- type: review-fix
- area: platform/ocean-os/crates/ocean-runtime

## Change

Confirmed PR #560's remaining review finding: recovery renumbered retained
creation counters, causing later writes to sort before older retained artifacts
on subsequent recovery. Preserve recorded counters and resume the in-memory
sequence from their maximum. Added a regression filling twice the entry limit,
then recreating the store between each of 64 new writes, checking counters,
oldest-first durable eviction and exact surviving text. Updated the owning
runtime devlog; ownership and child indexes are unchanged.

## Validation

From `platform/ocean-os`:

- New regression failed before the fix (retained counters 65–128 became 1–64).
- `cargo test --locked -p ocean-runtime --lib artifacts::tests`: 15 passed.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`: 9 passed.
- `cargo fmt -p ocean-runtime -- --check`: passed.
- `cargo fmt --all -- --check`: blocked by pre-existing formatting differences
  in ocean-daemon, ocean-hashline, ocean-oauth and ocean-tui; left untouched.
- `cargo clippy --locked -p ocean-runtime --lib --tests -- -D warnings`:
  blocked by existing `clippy::doc_lazy_continuation` errors in
  `crates/ocean-hashline/src/snapshot.rs:9–10`; left untouched.

No dependencies or workflows changed. Changes remain in the working copy for
AgentsWorld to commit and publish under this run's instructions.
