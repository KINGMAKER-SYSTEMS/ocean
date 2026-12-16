# prepare.rs skill parsing unit tests (#1302)

- worktree: factory/1302-ocean-longhouse-prepare-rs-unit-2794e2
- date: 2026-12-16
- time: 21:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-longhouse/src/prepare.rs

Added direct tests for parse_skill_md (frontmatter name, heading fallback, empty
name, missing description), header_before_error (broken YAML after valid
fields) and is_relevance_term (short domain terms vs filler). No production
code changed.

Validation: `cargo test -p ocean-longhouse --lib prepare::tests`.
