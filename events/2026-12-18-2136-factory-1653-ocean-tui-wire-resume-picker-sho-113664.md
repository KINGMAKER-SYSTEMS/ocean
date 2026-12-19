# Wire resume picker show-all toggle and title/age/cwd rows (#1653)

- worktree: factory/1653-ocean-tui-wire-resume-picker-sho-113664
- date: 2026-12-18
- time: 21:36 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast) on rt-server-1 (factory run ocean-1653-113664, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo fmt -p ocean-tui` and
  `cargo test --locked -p ocean-tui --bin ocean-tui shell::app::tests::resume`
  (8 passed, 0 failed) from `platform/ocean-os`.
  `cargo clippy --locked -p ocean-tui --bin ocean-tui --tests -- -D warnings`
  reported no findings in the changed files; it failed on pre-existing lints in
  untouched `client.rs`, `workflow_graph.rs`, and `daemon_boot.rs`.

The resume picker loads through `discover_for_resume`. `Ctrl+a` toggles
show-all and a same-mode refresh can stay in flight; completions are kept only
when the workspace and `include_all` still match. Rows show a sanitized title,
short cwd, and age, title first. The overlay title adds `all` and/or `recent`,
and a global fallback does not claim the sessions are missing from this workspace.
