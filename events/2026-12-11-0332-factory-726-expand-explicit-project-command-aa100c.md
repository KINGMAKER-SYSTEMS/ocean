# Explicit project-command turn admission (#726)

- date: 2026-12-11
- time: 03:32 America/New_York
- agent: codex (codex), studio, factory run ocean-726-aa100c, attempt 1
- worktree: factory/726-expand-explicit-project-command-aa100c
- type: feature
- area: Ocean SDK, agent project commands, daemon turn admission

Adds strict explicit invocation intent, fresh grant/template validation, canonical
cwd retention and bounded literal expansion before admission/persistence. Ordinary
requests retain None; no TUI invocation. Catalog bounds/parsing stay intact.
The required workspace check also exposed a pre-existing CLI response fixture
missing `tool_activity`; its neutral empty value restores test compilation.
Regression coverage includes literal/empty arguments, exact byte limits, changed
and nested roots, revoked grants, refused commands and admitted session history.

Validation (passed from `platform/ocean-os`):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_command` (6 tests)
- `cargo test --locked -p ocean-agent-sdk`
- `cargo check --locked --workspace --tests`
- `cargo clippy --locked -p ocean-agent-sdk --all-targets -- -D warnings`
- `cargo xtask docs-check`
- Changed-file `rustfmt --edition 2021 --config skip_children=true --check` and `git diff --check`.

Exact-head independent review and issue #54 maintainer approval remain release
gates; this run does not push, publish, merge, install or deploy.
