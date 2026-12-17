# Fall back to /bin/sh in TermPane::new when $SHELL is unset (#1354)

- worktree: factory/1354-follow-up-for-pr-1336-have-termp-a88af9
- date: 2026-12-17
- time: 03:20 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: fix
- area: ocean-tui/src/shell/pty.rs

Follow-up to PR #1336: `TermPane::new` fell back to `/bin/zsh` when `$SHELL`
was unset, which is missing on Linux runners. Added a small `resolve_shell`
helper taking `Option<String>` and returning `/bin/sh` for the unset case, and
`TermPane::new` now passes `std::env::var("SHELL").ok()` into it. `/bin/sh`
exists on every POSIX system, so Linux CI runners can now start a terminal
pane shell without `$SHELL` set.

Validation: `cargo test -p ocean-tui paste_tests` passes 4/4, including two
new unit tests (`shell_falls_back_to_bin_sh_when_env_unset`,
`shell_uses_env_when_set`) covering both the unset and set branches of
`resolve_shell`.
