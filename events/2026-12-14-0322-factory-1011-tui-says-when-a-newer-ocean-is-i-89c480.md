time: 2026-12-14 03:22 UTC
agent: codex-rt (codex)
worktree: factory/1011-tui-says-when-a-newer-ocean-is-i-89c480
type: conflict resolution
area: Ocean OS crate index

Preserve the local-model picker rendering and installed-update notice in the
TUI child devlog index.

Validation: `cargo xtask docs-check` passed. `git diff --check` passed, and
the resolved crate index contains no conflict markers.
