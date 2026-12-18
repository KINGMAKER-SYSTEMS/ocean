# Unit-test pure helper functions in ocean-longhouse (#1584)

- worktree: factory/1584-unit-test-pure-helper-functions-554c47
- date: 2026-12-18
- time: 02:05 EST
- agent: ocean-antigravity-claude (factory run ocean-1584-554c47, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse
- validation: `cargo test -p ocean-longhouse --lib` from platform/ocean-os and
  `rustfmt --check --edition 2021` on each modified file (see run summary for result).

Part of the #1553 pure-helper coverage sweep (#1559). Adds direct unit tests, with
no production code edits, for the prompt builders and `federation_label` in
`convene.rs`, `parse_federation` and `pretty` in `longhouse_provider.rs`,
`first_unused_group_candidate`, `oldest_leader_supporter` and `challenge_candidate`
in `planner.rs`, and `silent_headroom` and `reviewer_profile` in `evidence.rs`.
