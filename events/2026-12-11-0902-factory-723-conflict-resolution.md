# Issue #723 / PR #730 — runtime devlog conflict resolution

- date: 2026-12-11
- time: 09:02 UTC
- worktree: factory/723-factor-bounded-web-transport-and-920147
- agent: codex (codex) on studio
- type: documentation
- area: ocean-runtime devlog

Resolved the runtime AGENTS.md conflict by keeping main's complete exact-body
session recovery and registered redirect/readback contract together with the PR's
web-fetch unit-test command. The public destination policy remains intact.
No runtime code or existing event entries were edited during this resolution.

Validation from `platform/ocean-os/`: `cargo xtask docs-check` passed (32 packages,
182 active Markdown files, 257 local links); `cargo test --locked -p xtask
docs_check::tests` passed (6 tests). `git diff --check` passed and a working-copy
conflict-marker scan found no remaining markers. No formatter/lint lane applies
to these Markdown-only edits in the root CI workflow.
