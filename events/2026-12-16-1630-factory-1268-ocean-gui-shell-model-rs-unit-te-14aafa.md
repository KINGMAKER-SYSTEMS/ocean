# ocean-gui shell model path and UTF-16 helper tests (#1268)

- worktree: factory/1268-ocean-gui-shell-model-rs-unit-te-14aafa
- date: 2026-12-16
- time: 16:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: apps/ocean-surface/crates/ocean-gui/src/shell/model.rs

Added eight direct tests in `mod tests` for the UTF-16 offset/range helpers,
normalize_markdown_target, path_matches_active, entry_has_markdown,
first_markdown_path, non_empty_path and max_document_start_line. No production
code changed.

Validation: `cargo test -p ocean-gui` cannot build on this host because gpui's
build script needs the Metal shader compiler (`xcrun metal` missing). The
helpers and the new tests were copied verbatim into a standalone rustc harness:
8 passed. `cargo fmt -p ocean-gui -- --check` is clean.
