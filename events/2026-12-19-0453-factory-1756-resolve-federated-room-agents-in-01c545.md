# Resolve federated room agents in per-agent settings routes (#1756)

- worktree: factory/1756-resolve-federated-room-agents-in-01c545
- date: 2026-12-19
- time: 04:53 UTC
- agent: ocean-api (anthropic/claude-sonnet-5-5) on local (factory run ocean-1756-01c545, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon federated_room_agent_settings_resolve_owned_bound_agents` (failed before the fix with 404 `agent_not_in_room` for a bound federated agent, passes after) and `p4_settings_tools_and_thread_reply_resume_a_parked_run` (Local roster path) from `platform/ocean-os`; `cargo clippy --locked -p ocean-daemon`; `cargo fmt -p ocean-daemon -- --check`.

`room_agent_or_error` resolved agents only from the local roster, which on a federated room holds just the credential-owning human, so GET/PUT `.../agents/{agent_id}/settings` answered 404 for every federated agent. Local rooms keep the roster path. Non-Local rooms now resolve through the new `room_agent_authority::federated_owned_agent_member` helper: the id must be an `access.members` Agent with `local_binding_available == Some(true)` whose `owner_member_id` is the credential's local human. Remote agents, human members, other owners' agents and unknown ids still answer 404 `agent_not_in_room`; unknown rooms still answer 404 `room_not_found`. Settings storage is unchanged.
