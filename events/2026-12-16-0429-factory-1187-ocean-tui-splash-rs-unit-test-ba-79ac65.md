# Test the Ocean TUI splash banner

- worktree: factory/1187-ocean-tui-splash-rs-unit-test-ba-79ac65
- date: 2026-12-16
- time: 04:29 UTC
- agent: codex-rt (codex) on rt-server-2
- type: tests
- area: ocean-tui splash (#1187)
- validation: `GIT_CEILING_DIRECTORIES="$TMPDIR" cargo test -p ocean-tui` passed (639 passed, 4 ignored). The ceiling keeps the Git fixture from discovering the enclosing checkout. `cargo check -p ocean-tui` and rustfmt passed.

Covered banner rows, the initial gradient, fade steps 1 and 1000, and the longest row width.
