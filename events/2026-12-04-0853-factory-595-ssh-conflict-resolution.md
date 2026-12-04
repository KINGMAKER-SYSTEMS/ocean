# Device SSH conflict resolution (#595 / PR #596)

date: 2026-12-04
time: 08:53 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/595-make-device-ssh-authentication-e-274141
type: conflict-resolution
area: ocean-daemon/device_actions/ssh

Resolved the shell-word test's overlapping NUL suffix changes using the byte
string spelling while preserving main's success and empty-stderr assertions.
Retained the PR's identity-only authentication options and exact argv fixture.
Updated the daemon devlog with the transport invariant and focused command.
No new transport behavior or dependencies; no live SSH calls.

Validation:
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions/ssh.rs`
  from `platform/ocean-os`: passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon device_actions::ssh`
  from `platform/ocean-os`: blocked by existing test compilation errors in
  untouched `room_tools.rs` (RunTracker::start Option arguments at 1254–1255
  and non-move handler closure at 1392).
- `cargo test --offline --manifest-path .factory-scratch/ssh-tests/Cargo.toml ssh::tests`
  from repository root: all four tests passed. The scratch-only harness imports
  the actual resolved source file by path, using its existing unit tests and
  workspace-compatible dependencies; it does not copy or modify the module.
- Conflict-marker scan and `git diff --check`: passed.

Builds and temporary files use the requested worktree-local scratch paths.
Routine CI has build-only gates, not formatter or lint jobs. No full suite run.
