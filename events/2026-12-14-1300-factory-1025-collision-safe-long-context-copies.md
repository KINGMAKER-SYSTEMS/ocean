time: 2026-12-14 13:00 UTC
agent: ocean-api
worktree: factory/1025-create-collision-safe-long-conte-059745
type: feature
area: Ocean daemon Ollama pull long-context copies

Added optional `context` (`max` or token count) to `POST /v1/models/pull`: after
pull and show, tool-capable models below the target get a collision-safe
`<base>:long-context` copy via `/api/create` (`state=creating`,
`long_context_model` on success). No new routes. Updated the operator guide and
daemon AGENTS.md; tests in tests/model_pull/copy.rs.
Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon model_pull`,
`cargo test --locked -p ocean-daemon`, `cargo fmt -p ocean-daemon -- --check`.
