# Preserve uncooled device-action settlement timestamps

- date: 2026-12-04
- time: 07:35 local
- worktree: factory/602-isolate-device-action-quota-repl-a90498
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: review repair
- area: platform/ocean-os/crates/ocean-daemon/device_actions

PR #607's unresolved finding is correct: uncooled reservations have no exclusive
attempt id, so settlement returned before persisting the completion timestamp.
Persist the monotonic last-settlement timestamp for successful/failed uncooled
attempts too, without creating a fence or clearing another attempt's fence.
Refusals without a matching reservation still leave quota state unchanged.
Added a table-driven fixture covering successful/failed overlapping uncooled
attempts, with/without a daily cap, snapshot reopen and enabling a cooldown.
Updated the owning daemon devlog contract; no ownership/index routes changed.

Validation (from platform/ocean-os unless otherwise noted):
- `cargo check -p ocean-daemon`: passed (existing warnings).
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions.rs`: passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon device_actions`: blocked
  before tests execute by existing room_tools.rs test compilation errors:
  RunTracker::start receives integers instead of Option<u64> at 1254–1255;
  route closure at 1392 borrows captured without move.
- `cargo fmt --all -- --check`: fails on unchanged ocean-hashline integration
  tests, ocean-oauth providers and ocean-tui slash tests; modified Rust file passes.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon -- -D warnings`:
  blocked by existing doc_lazy_continuation errors in ocean-hashline/src/snapshot.rs:9–10.
- `git diff --check` (repository root): passed.
- Independent read-only security/correctness review of the final source diff:
  no actionable findings; confirmed foreign fences and refusal noninterference.

Used supplied worktree-local TMPDIR, CARGO_HOME and CARGO_TARGET_DIR. Cleared
RUSTC_WRAPPER for checks after inherited sccache failed with SUN_LEN socket path
length. No unrelated sources or CI configuration changed. Tests remain unproven
until the existing test-target compilation errors are repaired.
