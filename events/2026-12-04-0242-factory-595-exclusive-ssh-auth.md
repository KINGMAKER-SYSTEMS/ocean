# Device SSH exclusive authentication (#595)

date: 2026-12-04
time: 02:42 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/595-make-device-ssh-authentication-e-274141
type: security-fix
area: ocean-daemon/device_actions/ssh

Explicitly enable public-key authentication and disable password,
keyboard-interactive, GSSAPI, and hostbased authentication. Preserve the
existing dedicated identity, no-agent, no-multiplexing options and normal
OpenSSH host verification. The local stub test pins the entire argument list.
Remove only the two tracked component-local factory scratch artifacts and
ignore that scratch directory. No live SSH calls or successor activation.

Validation: `rustfmt --edition 2021 --check
crates/ocean-daemon/src/device_actions/ssh.rs` and `git diff --check` passed.
`cargo fmt --all -- --check` reports pre-existing formatting differences in
untouched ocean-hashline, ocean-oauth, and ocean-tui files; those remain unchanged.
Focused `cargo test --locked -p ocean-daemon device_actions::ssh` and
`cargo check --locked -p ocean-daemon` run with worktree-local scratch paths,
two build jobs, and `RUSTC_WRAPPER=` because sccache rejects the long socket
path. Final test/check and exact-head independent security review results are
reported by the factory worker rather than appended to this frozen entry.
