# Test search_bytes request validation limits

- worktree: factory/2252-ocean-search-test-search-bytes-r-58d244
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-search tests (#2252)
- validation: `cargo test --locked -p ocean-search --test options_validation`; `cargo clippy --locked -p ocean-search --test options_validation -- -D warnings`.

Adds tests/options_validation.rs covering pattern-byte, context-before, context-sum and offset-plus-limit overflow rejections, plus a passing context-sum boundary case.
