# Surface subscribes to provider_waiting and shows a waiting status

- worktree: factory/2381-surface-subscribe-to-provider-wa-f3e1d8
- time: 23:31
- date: 2026-12-21
- agent: claude (claude sonnet)
- type: feat
- area: apps/ocean-surface/crates/ocean-surface-ui (daemon.rs)
- issue: KINGMAKER-SYSTEMS/ocean#2381

## Change

Added `provider_waiting` to `AGENT_EVENT_NAMES` and a `ProviderWaiting` variant to the
surface's `AgentEvent`. For the live turn it sets the status line to
"Waiting for local model…"; other turns are ignored. The line is cleared by the
existing transient-status reset on the next progress, turn start or turn finish.
Added tests modelled on the provider_retrying ones. `agent_events_reset.rs` has no
event-name list, so it is unchanged.

## Validation

- `cargo test -p ocean-surface-ui --bin ocean-surface-ui -- provider_ agent_event_names`: 12 passed, 0 failed.
- `rustfmt --edition 2021 --check crates/ocean-surface-ui/src/daemon.rs`: clean.
