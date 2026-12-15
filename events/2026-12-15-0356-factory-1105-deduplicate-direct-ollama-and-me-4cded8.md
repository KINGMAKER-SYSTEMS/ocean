# Deduplicate direct Ollama and mesh catalog entries (#1105)

worktree: factory/1105-deduplicate-direct-ollama-and-me-4cded8
date: 2026-12-15
time: 03:56 UTC
agent: codex-rt (codex)
type: fix
area: Ocean OS daemon model discovery and catalog

Match direct and mesh routes by normalized serving root and compatible model identity.
Prefer direct routes and merge serving metadata across models, routes and picker.
Keep mesh IDs in discovery and preserve the current selection and bare-ID round trips.

Validation from platform/ocean-os

- `cargo test -p ocean-daemon model_catalog` passed 18 tests.
- `cargo test -p ocean-daemon local_model_discovery` passed 41 tests.
- Targeted rustfmt checks and `git diff --check` passed.
