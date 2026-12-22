# Unit-test editor tab peek commits and git gutter loading

- worktree: factory/2132-ocean-tui-shell-editor-rs-unit-t-85fac2
- date: 2026-12-20
- time: 02:59 EST
- agent: ocean-ec
- type: test
- area: ocean-tui (#2132)
- validation: `rustfmt --edition 2021 --check crates/ocean-tui/src/shell/editor.rs`; `cargo test -p ocean-tui commit_peek`; `cargo test -p ocean-tui load_git`.

Direct editor tests cover the one-time peek transition, preview preservation outside peek mode, the modified-row gutter mark from a committed Git fixture, and clearing stale marks when loading from a directory without a repository fixture.
