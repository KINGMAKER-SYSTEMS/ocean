# Repair the daemon SSH argument fixture

- date: 2026-12-11
- time: 05:47 UTC
- worktree: factory/689-repair-the-daemon-ssh-argument-f-bfbd83
- agent: codex (codex)
- type: fix
- area: ocean-os daemon device actions

Make the SSH test stub emit its JSON through a constant `printf` format and a
separate data operand, avoiding implementation-specific interpretation of
backslash escapes while preserving the exact SSH argv and host-verification
assertions. No workflow or live SSH behavior changes.

## Validation

From `platform/ocean-os`:
- `cargo test --locked -p ocean-daemon device_actions::ssh::tests::exact_arguments_exclusive_identity_and_json_output`: passed; 1 test passed.
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions/ssh.rs`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests --no-deps`: passed with pre-existing warnings outside this change.
- `cargo fmt --all -- --check`: blocked by pre-existing formatting diffs in
  `ocean-hashline`, `ocean-oauth`, and `ocean-tui`; no unrelated files changed.
