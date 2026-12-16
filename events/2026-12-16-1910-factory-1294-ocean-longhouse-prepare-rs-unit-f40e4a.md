# Longhouse prepare.rs term and loader unit tests (#1294)

- worktree: factory/1294-ocean-longhouse-prepare-rs-unit-f40e4a
- date: 2026-12-16
- time: 19:10 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-longhouse/src/prepare.rs

Added direct unit tests for metadata_terms, is_stop_word_ascii_case,
metadata_contains_term, generic_description_terms, parse_workflow_md and
parse_skill_yaml. No production code changed.

Validation: `cargo test -p ocean-longhouse prepare::` and
`rustfmt --edition 2021 --check` on `prepare.rs`.
