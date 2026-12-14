time: 2026-12-14 01:34 UTC
agent: ocean-antigravity-claude
worktree: factory/1003-add-post-v1-models-load-to-prelo-71cd5f
type: feature
area: Ocean OS daemon model picker (POST /v1/models/load)

Added `POST /v1/models/load` (`crates/ocean-daemon/src/model_load.rs`): preloads
an Ollama model on this machine or a mesh peer, answers 202 with the models
loaded before, 409 per endpoint while a load runs, and refreshes that endpoint's
discovery when the preload ends. Documented in the operator guide, the daemon
AGENTS.md and the ARCHITECTURE route count (155 -> 156).
Validation: `cargo test -p ocean-daemon --bin ocean-daemon model_load`,
`router_contract`; `cargo fmt --check`; `cargo clippy -p ocean-daemon`.
