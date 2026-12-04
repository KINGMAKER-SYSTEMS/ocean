# Reject flag-shaped device action argument values (#599)

date: 2026-12-04
time: 06:07 EST (America/New_York)
agent: codex (factory run ocean-599-f72d1a, attempt 2)
worktree: factory/599-reject-flag-shaped-device-action-f72d1a
type: security-fix
area: ocean-daemon/device_actions/registry

The daemon rejects argument slot values starting with `-` before constructing
argv. This applies to every declared argument type. The template supplies fixed
command words, and the daemon injects the requester from the Room binding.
PR #604 review identified missing handoff records. The daemon devlog now
documents the validation policy alongside the focused registry test command.

## Validation

`rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions/registry.rs`
passed. `cargo fmt --all -- --check` flagged existing formatting in
`ocean-hashline`, `ocean-oauth`, and `ocean-tui`.

`cargo test --offline registry::tests` passed all 11 registry tests and
`cargo clippy --offline --tests -- -D warnings` passed in a scratch harness
that compiled the repository's `registry.rs` directly. The daemon test,
`cargo check --locked -p ocean-daemon`, and daemon Clippy stopped before
compilation because the local cache lacked the `ahash` 0.8.12 archive and
crates.io was unreachable. GitHub's Build Ocean job passed for reviewed
commit `4392b4a4`. `cargo xtask docs-check` and `git diff --check` passed.
