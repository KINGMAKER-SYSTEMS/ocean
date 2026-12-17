# ocean-context replay rev_list unit tests (#1343)

- worktree: factory/1343-ocean-context-replay-rs-unit-tes-e7acaa
- date: 2026-12-17
- time: 00:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1343-e7acaa)
- type: tests
- area: platform/ocean-os/crates/ocean-context/src/replay.rs

Added a `#[cfg(test)]` module that builds a temp git repo with three commits and
tests `rev_list`: commits after `from` oldest first, empty when `from` is HEAD,
and Err for an unknown ref. Tests skip only when git is missing. No non-test
line changed.

Validation: `cargo test -p ocean-context replay::` from `platform/ocean-os`.
