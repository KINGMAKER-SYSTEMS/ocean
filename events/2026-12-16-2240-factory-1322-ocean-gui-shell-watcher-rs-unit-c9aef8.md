# ocean-gui shell/watcher.rs ignored_path and is_markdown_path unit tests (#1322)

- worktree: factory/1322-ocean-gui-shell-watcher-rs-unit-c9aef8
- date: 2026-12-16
- time: 22:40 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1322-c9aef8)
- type: tests
- area: apps/ocean-surface/crates/ocean-gui/src/shell/watcher.rs

Added direct unit tests for the private helpers ignored_path (dot-dirs, target,
node_modules as exact components; targets/notes not ignored) and is_markdown_path
(md/markdown case-insensitive; txt, no extension, e.md.bak rejected; trailing
slash handled as Path::new normalizes it). No production code changed.

Validation: rustfmt clean; `cargo test -p ocean-gui shell::watcher::` could not
build here (gpui needs the Metal shader compiler, absent on this host), so the
helpers and new tests were compiled and run standalone with rustc --test (5 passed).
