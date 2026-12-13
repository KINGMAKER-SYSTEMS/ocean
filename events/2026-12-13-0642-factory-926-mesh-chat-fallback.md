# Keep mesh chat fallbacks compatible with turn controls

- date: 2026-12-13
- time: 06:42 UTC
- worktree: factory/926-chat-on-a-studio-mesh-model-dies-9c409e
- agent: codex-rt (codex) on maj
- type: fix
- area: platform/ocean-os (ocean-agent)

Both failover paths skip native CLI candidates that would reject the turn's
controls. A mesh turn can use a configured local API fallback with its client
tools intact. An unavailable mesh route with no alternate reports a plain
terminal error.

Validation: `cargo test --locked -p ocean-agent --lib fallback` (11 passed);
`cargo test --locked -p ocean-agent --lib selection_failover` (5 passed);
`cargo fmt -p ocean-agent -- --check`;
`cargo clippy --locked -p ocean-agent --tests` (existing warnings);
`cargo build --locked -p ocean-daemon`. An isolated daemon with a refusing
Studio endpoint and an Ollama HTTP fixture returned a reply and showed a
completed, error-free request in `GET /v1/requests`.
