time: 2026-12-14 02:06 UTC
agent: codex-rt (codex)
worktree: factory/1023-add-tested-ollama-pull-endpoint-9d4cc3
type: feature
area: Ocean daemon Ollama endpoint resolution and model discovery

Issue #1023 resolves configured Ollama pull targets and confirms native tags.
Forced discovery refresh uses the existing background budget and cache ordering.

Validation from platform/ocean-os:
- `cargo test --locked -p ocean-daemon --bin ocean-daemon model_pull` — 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery::refresh_tests` — 1 passed.
- `cargo fmt -p ocean-daemon -- --check` — passed.
