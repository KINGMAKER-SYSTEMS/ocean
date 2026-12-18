time:      [14:50] [12-18-26]
agent:     [ocean-grok] [grok-4.7-build-fast]
worktree:  factory/1648-ocean-tui-print-a-resume-command-b207c6
type:      [feature-request]
area:      [frontend]

A clean Ocean TUI exit with a session bound now prints one `Resume this chat: ocean --session <uuid>` line on the primary screen after the alternate screen is restored. `format_resume_line` joins the argv `shell/resume.rs` `build_argv` already builds for OSC 7577, and adds `--url` only when the daemon URL is not the default. Quitting the start menu, an error return, and a panic print nothing. Issue #1648.
________________________________________________________________________________

## Validation

From `platform/ocean-os`: `cargo test --locked -p ocean-tui shell::resume` passed (9 tests). `cargo clippy --locked -p ocean-tui --tests --no-deps` still fails on a pre-existing `clippy::unused_io_amount` deny in untouched `shell/daemon_boot.rs`; the edited files produced no clippy warnings. `rustfmt --edition 2021 --check` on the three edited Rust files passed.
