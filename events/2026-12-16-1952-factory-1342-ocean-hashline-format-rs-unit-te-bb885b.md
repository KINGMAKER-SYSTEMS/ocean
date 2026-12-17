# ocean-hashline format.rs unit tests (#1342)

- worktree: factory/1342-ocean-hashline-format-rs-unit-te-bb885b
- date: 2026-12-16
- time: 19:52 UTC
- agent: ocean-claude (claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1342-bb885b)
- type: tests
- area: platform/ocean-os/crates/ocean-hashline/src/format.rs

Added a `#[cfg(test)]` module pinning `format_header` (plain path and path with
spaces), `Op::anchor_span` (anchored and `None`), and the exact `Display`
output of `Op`, `Section` and `Patch`. No non-test line changed.

Validation: `cargo test -p ocean-hashline format::` from `platform/ocean-os`;
`rustfmt --check` on the changed file.
