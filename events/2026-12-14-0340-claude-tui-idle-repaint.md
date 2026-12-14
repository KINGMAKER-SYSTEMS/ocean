time: 2026-12-14 03:40 UTC
agent: claude-code (claude-opus-5-5)
worktree: claude/tui-idle-repaint
type: fix
area: Ocean OS TUI

The TUI repainted unchanged frames at the 30 Hz tick while a turn was busy or
any embedded shell existed, and twice a second when idle (Files rescan and Git
result). On a 4-core host a TUI watching a long turn held 24-40% of a core on
its main thread for hours; every frame was ratatui's 25-byte empty diff plus a
/dev/tty open from autoresize. The loop now repaints only on real change:
actions unless they provably change nothing, PTY output, editor settling,
notice expiry, a changed Files listing, FLOW rail text the clock moved, and a
phase-locked clock grid for dictation (10 fps) and minute-granularity ages
(30 s).

Validation: `cargo test --locked -p ocean-tui` passed with 614 tests and 4
ignored; `cargo test --locked -p ocean-tui --bin ocean-tui repaint` covers the
new pacing. `cargo fmt --all -- --check` passed. Clippy with `--no-deps` and
`-D warnings` passed for all ocean-tui targets apart from three existing
toolchain lints in untouched files (`manual_is_multiple_of` in client.rs,
`collapsible_match` in workflow_graph.rs, `unused_io_amount` in the
daemon_boot.rs test). Under a tmux PTY with strace, frames per second fell
from 30.6 to 1.0 with an idle shell open, from 31.9 to 2.3 while latched busy
on a session, and from 1.7 to 0.6 idle; empty-diff frames went from 29-31/s
to 0.1-2.3/s. `cargo build -p ocean-tui --release` passed.
