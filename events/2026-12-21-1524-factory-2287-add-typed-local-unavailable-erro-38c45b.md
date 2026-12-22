# Typed local-unavailable error; skip round retry for it

- worktree: factory/2287-add-typed-local-unavailable-erro-38c45b
- date: 2026-12-21
- time: 15:24 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-protocol, ocean-runtime, ocean-agent (#2287, part of #2263)
- validation: `cargo test -p ocean-protocol error`; `cargo test -p ocean-runtime a_busy_or_silent_local_model`; `cargo build -p ocean-agent`.

Adds `LOCAL_UNAVAILABLE` and `Error::is_local_unavailable`; the agent loop no longer retries a round on that error so provider fallback can act. Two ocean-agent tests now put the Claude Code credential in the turn env.
