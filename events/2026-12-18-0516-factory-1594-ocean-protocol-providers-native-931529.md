# ocean-protocol providers/native_cli.rs: unit-test antigravity_notice (#1594)

- worktree: factory/1594-ocean-protocol-providers-native-931529
- date: 2026-12-18
- time: 05:16 EST
- agent: glm-studio (claude sonnet) (factory run ocean-1594-931529, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: from platform/ocean-os, `cargo test --locked -p ocean-protocol --lib
  providers::native_cli` (29 passed), `cargo clippy --locked -p ocean-protocol --lib`,
  and `rustfmt --check --edition 2021` on the modified file.

Adds a direct unit test for `antigravity_notice`: every canned prefix
("authentication required", "not logged in to antigravity", and the four quota
phrasings), the warning sign with and without U+FE0F, second-word matches,
prefixes glued to an alphanumeric or underscore (None), ordinary output and the
empty string (None), and the 400-char cap boundary. Test-only; no production
code changed.
