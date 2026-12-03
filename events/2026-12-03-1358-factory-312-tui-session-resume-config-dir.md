# TUI session resume follows the daemon config dir and strips the TAURI tag

- date: 2026-12-03
- time: 13:58 local
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/312-tui-session-resume-ignores-ocean-37991e
- type: bugfix
- area: platform/ocean-os/crates/ocean-tui

Issue #312. Session discovery (resume picker and left session rail) and
`ocean <session-id>` resolve read `$HOME/.config/ocean-rs/sessions` directly,
so a daemon running with `OCEAN_CONFIG_DIR` or `XDG_CONFIG_HOME` set had
sessions the TUI could not find, and with `HOME` unset the path became the
relative `.config/ocean-rs/sessions`. `shell/sessions.rs` now builds the store
path from `sessions_dir()`: the shared `ocean_providers::default_config_dir`
resolver (explicit override → XDG → HOME, Windows `USERPROFILE` → `./.ocean-rs`)
plus `sessions`, the same chain the daemon uses through
`ocean_agent::config_dir_from_env`. The `home()` helper is removed.

The desktop app's `[TAURI]` surface flag was missing from `CLIENT_TAGS`, so
rail titles and resumed history for desktop-started sessions showed the raw
tag. Added `tauri`; the list again mirrors every flag `ocean-agent`'s
`surface_flag` emits. Updated the owning `ocean-tui/AGENTS.md`; child indexes
are unchanged.

## Validation

From `platform/ocean-os`:

- `cargo test --locked -p ocean-tui shell::sessions::`: 13 passed, 2 ignored
  (pre-existing machine-specific live dumps). New regressions cover the
  resolver precedence, the no-home fallback, discover + resolve through an
  `OCEAN_CONFIG_DIR` profile, and every surface flag stripped from rail titles
  and history.
- The four new tests fail against the old `HOME` join and 11-tag list, and pass
  with the fix.
- `cargo fmt -p ocean-tui -- --check`: only the pre-existing difference in
  `shell/slash.rs`; `rustfmt --check` on `sessions.rs` passes.
- `cargo clippy --locked -p ocean-tui --tests --no-deps`: no new findings;
  existing warnings in unchanged files left untouched.

No dependencies or workflows changed. Changes remain in the working copy for
AgentsWorld to commit and publish under this run's instructions.
