time: 2026-12-15 03:57 UTC
agent: codex-rt (codex)
worktree: factory/1104-clean-canonical-model-labels-and-c9b465
type: fix
area: Ocean OS provider catalog, daemon model picker and TUI credentials (#1104)

Removed plan and transport suffixes from static and discovered model labels.
Preserved model variants, provider-qualified IDs, effort choices and auth
blocks. The picker and credential popup use short provider headings.
Regression fixtures cover equal labels across providers and Orchestrator Neon.

Validation passed from platform/ocean-os
- cargo test -p ocean-providers
- cargo test -p ocean-daemon model_catalog
- cargo test -p ocean-daemon model_picker
- cargo test -p ocean-tui -- login_popup models_picker
- cargo check -p ocean-tui
- rustfmt --check on the five changed Rust files
- git diff --check
