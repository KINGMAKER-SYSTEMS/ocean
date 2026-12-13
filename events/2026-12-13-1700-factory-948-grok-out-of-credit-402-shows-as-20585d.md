---
time: 2026-12-13 17:00 UTC
agent: ocean-api
worktree: factory/948-grok-out-of-credit-402-shows-as-20585d
type: fix
area: Ocean OS native CLI readiness (ocean-providers, ocean-protocol) and daemon /v1/models catalog
---

Grok Build 402 "usage balance exhausted" is now reported as `out of credit` in `native_cli_status.grok` instead of `not signed in`. Grok turns that hit the spent balance fail with a fixed error naming status 402 and "usage balance exhausted" so AgentsWorld can sideline the plan rather than charge attempts or cool hosts. The CLI's own message is not echoed.

Grok stdout parser failures are classified after a bounded stderr capture, so a 402 on stderr wins over a generic stdout error; stderr is readable without waiting for EOF.

Validation: `cargo test --locked -p ocean-protocol --lib native_cli` (25 passed) and `cargo test --locked -p ocean-providers native_cli` passed; `rustfmt --check` and `cargo clippy` clean on touched files; `cargo check -p ocean-daemon` run.
