# Restore ocean-daemon test compilation (#672)

- date: 2026-12-10
- time: 18:35 UTC
- worktree: factory/672-ocean-daemon-tests-don-t-compile-7832a2
- agent: codex (codex)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon test fixtures

Align the Room tool fixture with `RunTracker::start`'s optional scheduled-wake
sequence arguments and move the AgentsWorld fixture capture into its Axum
handler closure. Production daemon behavior is unchanged.

## Validation

- `cargo test --locked -p ocean-daemon --no-run`: passed; all daemon test
  executables compiled.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon
  room_tools::tests::post_text_trims_and_bounds -- --exact`: passed (1 test).
- `cargo fmt -p ocean-daemon -- --check`: passed.
