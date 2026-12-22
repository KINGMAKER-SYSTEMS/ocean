# Point Model::kimi_coding_k3 wire id at k3.1-pro

- worktree: factory/2210-point-model-kimi-coding-k3-wire-bf137e
- date: 2026-12-22
- time: 12:00 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: fix
- area: ocean-os ocean-protocol wire model (#2210)
- validation: `cargo test --locked -p ocean-protocol`; `cargo test --locked -p ocean-agent every_` (catalog wire-model tests); `rustfmt --check` on types.rs.

`Model::kimi_coding_k3` (ocean-protocol) now uses id `k3.1-pro` and name `Kimi K3.1 Pro (coding plan)`, matching the provider catalog. The documented_helpers test expects the new id. api, provider and base_url are unchanged.

`model_from_provider_config` (ocean-agent) sets the wire model id from the selected catalog id, so `k3.1-pro-highspeed` is not rewritten to `k3.1-pro`.
