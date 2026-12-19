# Wire ocean --continue (-c) flag and startup notice in ocean-tui (#1656)

- worktree: factory/1656-wire-ocean-continue-c-flag-and-s-856c07
- date: 2026-12-18
- time: 21:36 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1656-856c07, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo fmt -p ocean-tui -- --check` clean, `cargo check --locked -p ocean-tui` clean,
  and `cargo test --locked -p ocean-tui` (797 passed, 0 failed, 4 ignored) from `platform/ocean-os`;
  `cargo clippy --locked -p ocean-tui --all-targets` reported 0 warnings/errors in changed files
  (failed only on pre-existing `clippy::unused_io_amount` in untouched `crates/ocean-tui/src/shell/daemon_boot.rs:486`).

Wired `--continue` / `-c` on `Cli` in `crates/ocean-tui/src/main.rs` with `conflicts_with = "session"`
and forwarded `continue_session` to `shell::run`. Updated `shell::run` in `shell/mod.rs` to resolve
`sessions::latest_interactive` when `continue_latest` is true, resuming matches through
`App::resume_initial_session` or falling back to the normal startup chooser with an ephemeral
`"no previous interactive session found"` notice set via `pub(super) App::set_notice` right after
`splash::play`. Removed the temporary `#[allow(dead_code)]` attributes on `latest_interactive` and
`latest_interactive_in` in `shell/sessions.rs`, added clap and `App` unit tests, and updated
`platform/ocean-os/crates/ocean-tui/AGENTS.md`.
