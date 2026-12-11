# Correct daemon outbound URL policy (#693)

- date: 2026-12-11
- time: 05:54 UTC
- worktree: factory/693-correct-daemon-outbound-url-poli-b24ef8
- agent: codex-rt (codex)
- type: fix
- area: ocean-daemon room tools

Refuse the full IPv6 unique-local range through the standard IP predicate,
retain every existing URL and argument assertion, and cover both unique-local
prefixes. The same test exposed a tag-separation mismatch; align the daemon's
HTML stripping with the builtin tool without changing the existing assertion.

## Validation

From `platform/ocean-os` on the Ubuntu 26.10 factory worker (locked cached dependencies):

- `cargo test --locked -p ocean-daemon room_tools::tests::outbound_url_and_argument_policy`: 1 passed, 0 failed.
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/room_tools.rs`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps`: passed with existing warnings.
- `git diff --check`: passed.

The #682 CI workflow owner can remove exactly
`room_tools::tests::outbound_url_and_argument_policy` from the skip list when
workflow edits are authorized; no workflow was modified in this factory run.
