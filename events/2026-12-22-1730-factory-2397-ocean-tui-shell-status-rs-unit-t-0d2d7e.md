# Unit-test status.rs sanitize() directly

- worktree: factory/2397-ocean-tui-shell-status-rs-unit-t-0d2d7e
- date: 2026-12-22
- time: 17:30 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: ocean-os ocean-tui src/shell/status.rs (#2397)
- validation: `cargo test -p ocean-tui sanitize` (5 passed)

Added one test in the existing `status.rs` tests module that calls `sanitize` directly with the issue's cases: newline/tab mapped to spaces, BEL and ESC control characters stripped, a lone carriage return dropped, non-ASCII text (`héllo ☃`) unchanged, and empty input unchanged. No production code changed.
