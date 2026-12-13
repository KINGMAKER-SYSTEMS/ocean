# Resolve the provider refusal store index conflict

- date: 2026-12-13
- time: 07:10 UTC
- worktree: factory/895-add-persisted-credential-scoped-89b2c2
- agent: codex-rt (codex)
- type: docs
- area: platform/ocean-os/crates

Keep the local model metadata entry point from main and the credential-scoped
refusal store entry point from issue #895 in the workspace index.

Validation passed with `cargo xtask docs-check` (32 packages and 260 local links)
and `git diff --check`. No conflict markers remain in the index.
