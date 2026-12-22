# Unit-test normalize_generated_title directly

- worktree: factory/2415-ocean-agent-session-autotitle-rs-8257db
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-agent session/autotitle.rs (#2415)
- validation: `cargo test --locked -p ocean-agent autotitle`; rustfmt.

Added direct tests for `normalize_generated_title` in the existing test module: first non-empty line, surrounding quotes, trailing punctuation, whitespace collapse, seven-word cap, and None for blank or punctuation-only input. No production code changed.
