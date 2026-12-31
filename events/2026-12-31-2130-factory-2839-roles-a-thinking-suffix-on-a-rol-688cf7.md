---
time:      [21:30] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2839-roles-a-thinking-suffix-on-a-rol-688cf7
type:      [feat]
area:      [platform/ocean-os/crates/ocean-agent, platform/ocean-os/crates/ocean-daemon] `[roles]` thinking suffix
---

A `[roles]` value may end in `:<level>` (any `ThinkingLevel` name). `config/role_suffix.rs` (the role-alias resolution moved out of `config.rs`) cuts it at load into the new `DaemonConfig::role_thinking`; the alias resolves as before, the referring role's level wins along a chain, and any other suffix stays in the alias with one `warn`. A turn run with a role takes its level unless the turn sets one or names a `model_id` (`turn_thinking`); the post-turn advisor takes the `advisor` role's level unless its control names a model (`advisor_thinking`, through the new `AgentRuntime::complete_shaped_at`). Documented in `OCEAN_RUNTIME_OPERATOR_GUIDE.md`. `file-size-limits.txt` lowered for `ocean-agent/src/lib.rs` and `ocean-daemon/src/main.rs`.

Validation: `cargo test --locked -p ocean-agent --lib role`, `cargo test --locked -p ocean-daemon --bin ocean-daemon model_roles`.
