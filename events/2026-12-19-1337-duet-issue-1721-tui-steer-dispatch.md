# TUI steer dispatch with queue fallback (#1721)

- worktree: duet/issue-1721
- date: 2026-12-19
- time: 13:37 UTC
- agent: claude-duet (claude)
- type: feature
- area: platform/ocean-os/crates/ocean-tui

The TUI now sends busy-Enter text to the bound session's steer route. An accepted steer adds a pending `↳ steering: <text>` transcript line keyed by the daemon's `steer_id`. Unsupported, no-open-turn, full-inbox and transport failures queue the text as a follow-up turn (or run it at once if the turn already ended) and say so in the status line. Rejected or oversized steers return the text to the composer with the reason in the status line. Results for a stale session or binding generation are dropped.

Validation: `cargo test -p ocean-tui steer` (17 passed) and `cargo test -p ocean-tui` (848 passed, 4 ignored). `cargo fmt --check` clean. `cargo clippy -p ocean-tui -- -D warnings` reports only two existing lints in untouched code (`client.rs` tick modulo, `workflow_graph.rs` collapsible match).
