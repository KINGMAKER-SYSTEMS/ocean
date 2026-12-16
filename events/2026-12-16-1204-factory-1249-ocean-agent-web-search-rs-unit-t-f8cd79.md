# Web search output cap tests (#1249)

- worktree: factory/1249-ocean-agent-web-search-rs-unit-t-f8cd79
- date: 2026-12-16
- time: 12:04 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: ocean-agent/src/web_search.rs

Added offline tests for unchanged under-cap JSON, ordered prefix retention
when trimming by byte length, and the error when even empty results are too
large. A private generic output envelope accepts fixture hits while production
continues to serialize the same Brave hits.

Validation: `cargo test -p ocean-agent web_search` passed all 14 tests,
including the three new cases. File-scoped rustfmt passed. `cargo clippy
--locked -p ocean-agent --lib --tests -- -D warnings` stopped on four
errors in the unchanged `ocean-providers` dependency.
