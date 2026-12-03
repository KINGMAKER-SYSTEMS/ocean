# TUI session-resume config-dir tests: shared env lock and Windows-safe HOME fixture

- date: 2026-12-03
- time: 14:48 local
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/312-tui-session-resume-ignores-ocean-37991e
- type: review-fix
- area: platform/ocean-os/crates/ocean-tui

Attempt 2 for issue #312 (PR #570). Both Codex review findings were correct.

1. `sessions.rs` guarded its `OCEAN_CONFIG_DIR` tests with a module-local
   mutex, but `shell::history::tests::roundtrips_through_a_temp_file` set and
   removed `OCEAN_CONFIG_DIR` in the same process without that lock, so the
   two could interleave. The history test no longer touches the environment:
   `history_path()` now delegates to `history_path_with(ocean, xdg, home)`,
   the round-trip test constructs `PromptHistory` with an explicit temp path,
   and a new `path_follows_ocean_config_dir_then_xdg_then_home` covers the
   precedence order through injected values. The sessions tests remain the
   only writers of these variables in the `ocean-tui` binary, so the existing
   mutex plus `EnvGuard` now excludes every test that reads them.
2. The HOME-only assertion used `/fixture/home`, which is rooted but not
   absolute on Windows (`Path::is_absolute()` needs a drive prefix), so the
   resolver would select `USERPROFILE` or the `.ocean-rs` fallback there. The
   fixture is now built from `std::env::temp_dir()` (absolute on every
   platform) and `USERPROFILE` is pinned to a different directory, proving an
   absolute HOME still wins. A `#[cfg(windows)]` test covers the
   rooted-but-not-absolute HOME falling back to `USERPROFILE`.

No production code, dependencies, lockfiles or workflows changed. Updated the
owning `ocean-tui/AGENTS.md`; child indexes are unchanged.

## Validation

From `platform/ocean-os`:

- `cargo test --locked -p ocean-tui --bin ocean-tui -- shell::sessions:: shell::history::`:
  20 passed, 2 ignored (pre-existing machine-specific live dumps). The
  `#[cfg(windows)]` test is excluded from the macOS run; its logic mirrors
  `ocean-providers`' existing `windows_profile_refuses_relative_and_empty_implicit_homes`.
- The three environment-adjacent tests re-run 40 times at the default thread
  count: 0 failures.
- `rustfmt --edition 2021 --check` on `sessions.rs` and `history.rs`: clean.
- `cargo clippy --locked -p ocean-tui --tests --no-deps`: no findings in the
  changed files; pre-existing warnings elsewhere left untouched.

Changes remain in the working copy for AgentsWorld to commit and publish under
this run's instructions.
