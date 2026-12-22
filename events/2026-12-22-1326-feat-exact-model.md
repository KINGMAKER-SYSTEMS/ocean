# A turn can ask for exactly one model

- worktree: feat/exact-model
- date: 2026-12-22
- time: 13:26 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-agent-sdk src/lib.rs; ocean-agent src/lib.rs; ocean-daemon src/main.rs, src/model_catalog.rs
- validation: `cargo test --locked -p ocean-agent-sdk -p ocean-agent -p ocean-acp -p ocean-longhouse` (1,159 passed); `cargo test --locked -p ocean-daemon -p ocean-tui` (3 Longhouse skill tests fail on this Mac, the same 3 fail there on main; the rest pass); clippy with `-D warnings` for the SDK, agent, daemon and ACP crates; `cargo fmt --check`; `cargo xtask docs-check`

When a provider is limited, Ocean may run a turn on another provider, and only a named agent's package could forbid that. `AgentTurnRequest` now has `exact_model`: the turn runs on the requested model or fails with the provider's own error. Another login of the same provider may still serve it. An unknown role or an agent model that does not resolve also fails such a turn instead of running on the global model. The field is left off the wire when false, and `GET /v1/models` reports `exact_model: true` so that a caller can tell whether the daemon honors it. The TUI and web apps do not set it and keep failover.
