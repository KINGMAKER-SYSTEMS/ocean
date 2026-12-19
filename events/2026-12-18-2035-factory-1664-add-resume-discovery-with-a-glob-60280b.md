# Add resume discovery with global workspace fallback (#1664)

- worktree: factory/1664-add-resume-discovery-with-a-glob-60280b
- date: 2026-12-18
- time: 20:35 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1664-60280b, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo fmt -p ocean-tui -- --check` clean and
  `cargo test --locked -p ocean-tui sessions::` (28 passed, 0 failed, 2 ignored) from `platform/ocean-os`;
  `cargo clippy --locked -p ocean-tui --all-targets` reported 0 warnings/errors in changed files
  (failed only on pre-existing `clippy::unused_io_amount` in untouched `crates/ocean-tui/src/shell/daemon_boot.rs:486`).

Extracted the workspace-unscoped `parse_ocean_session` parser and `session_under_root` helper from
`ocean_session_from_value` in `shell/sessions.rs`, shared the `<base>/<bucket>/*.json` directory
walk via `walk_ocean_sessions` between `discover_in` and resume discovery, added `ResumeDiscovery`,
`discover_for_resume`, and `discover_for_resume_in` with UUID validation, `include_all` /
`is_interactive_client` filtering, and global fallback when the current root has no matches.
Documented `discover_for_resume` in `platform/ocean-os/crates/ocean-tui/AGENTS.md` and added
injected-store unit tests in `sessions.rs`.
