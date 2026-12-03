# Provider resolver test: native absolute HOME fixture

- date: 2026-12-03
- time: 15:34 local
- agent: ocean-glm (Ocean glm/glm-5.4)
- worktree: factory/312-tui-session-resume-ignores-ocean-37991e
- type: review-fix
- area: platform/ocean-os/crates/ocean-providers

Attempt 4 for issue #312 (PR #570). The single Codex review finding was
correct and is fixed.

`config_dir_from_matches_the_daemon_selection_order` used `/users/fixture` as
its HOME. That literal is rooted but not absolute on Windows
(`Path::is_absolute()` needs a drive prefix), so `home_dir_with` refused it;
with `profile` passed as `None` the HOME assertion got `None` instead of the
expected `.config/ocean-rs` path. The fixture is now built from
`std::env::temp_dir()` (absolute on every platform, no I/O — the directory is
never created), matching the TUI fixture corrected in attempt 2. A new
`#[cfg(windows)]` test pins the behaviour the finding described: a rooted
`/users/fixture` HOME yields to an absolute `USERPROFILE`, and with no profile
the selection is `None`.

No production code, dependencies, lockfiles or workflows changed. Updated the
owning `ocean-providers/AGENTS.md` with the absolute-HOME fixture rule; child
indexes are unchanged.

## Validation

From `platform/ocean-os`:

- `cargo test --locked -p ocean-providers profile`: 3 passed, 0 failed, 85
  filtered out. This is the release workflow's Windows profile-default command
  and includes the corrected test.
- `cargo clippy --locked -p ocean-providers --tests --no-deps`: 11 warnings,
  all pre-existing at the current head (same count and locations with the
  change stashed); none in the changed lines.
- `rustfmt --edition 2021 --check crates/ocean-providers/src/lib.rs`: clean.

Not verified: the Windows-only test was not executed. No Windows runner is
reachable from this macOS working copy (the pinned 1.97.0 toolchain has no
Windows std installed), so its correctness rests on the shared
`home_dir_with` body that the existing Windows tests
(`windows_profile_refuses_relative_and_empty_implicit_homes`) already cover.
The manual `windows_probe` dispatch of the release workflow runs this module
on `windows-2025`.

Changes remain in the working copy for AgentsWorld to commit and publish under
this run's instructions.
