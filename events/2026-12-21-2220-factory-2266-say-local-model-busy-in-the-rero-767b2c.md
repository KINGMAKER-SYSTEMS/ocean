# Say "local model busy" in the reroute notice

- worktree: factory/2266-say-local-model-busy-in-the-rero-767b2c
- date: 2026-12-21
- time: 22:20 EST
- agent: factory-claude (claude sonnet, ocean-2266-767b2c attempt 1)
- type: fix + test
- area: platform/ocean-os/crates/ocean-agent reroute reason (#2266)
- validation: `cargo test --locked -p ocean-agent --lib reroute_reason_names_a_busy_local_model`; `cargo fmt -p ocean-agent -- --check`.

A provider reroute caused by `Error::is_local_unavailable` (a busy or first-token-silent local model) now records the fixed reason "local model busy" in `reroute_reason_for`. Other 503s keep "server error".
