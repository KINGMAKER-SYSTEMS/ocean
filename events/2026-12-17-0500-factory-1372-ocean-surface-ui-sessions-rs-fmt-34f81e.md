# Make fmt_relative_time panic-free via a pure helper (#1372)

- worktree: factory/1372-ocean-surface-ui-sessions-rs-fmt-34f81e
- date: 2026-12-17
- time: 05:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test -p ocean-surface-ui sessions::tests`

Split the bucketing out of `fmt_relative_time` into pure `relative_time_label(updated_at, ts_ms, now_ms)`. The date prefix is now a char-safe 10-char truncation, so short ("2025") and non-ASCII timestamps no longer panic. Output for RFC3339 input is unchanged. Added boundary, NaN, short and non-ASCII tests.
