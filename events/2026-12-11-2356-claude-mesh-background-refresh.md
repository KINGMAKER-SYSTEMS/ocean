# Refresh mesh peers in the background

- date: 2026-12-11
- time: 23:56 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/mesh-background-refresh
- type: fix
- area: platform/ocean-os ocean-daemon local_model_discovery

A tailnet daemon that reaches the Studio only through a Tailscale relay
(about 560 ms per round trip) could not complete the 1.5 s listing request
while the Studio was busy. After a restart it listed no `@studio` routes
until a listing happened to fit, and every refresh ran inside a
`/v1/models` request.

A mesh peer that has a listing is now refreshed in a background task with a
10 s request and 20 s refresh budget, one at a time per peer, while its
listing is served immediately. A peer that misses the inline budget on its
first ask is retried the same way, so it is listed as soon as it can answer.
Local endpoints keep the inline refresh.

Validation: `cargo test -p ocean-daemon --bin ocean-daemon -- local_model_discovery model_catalog_`
including `a_mesh_peer_is_refreshed_without_waiting_on_it`,
`a_slow_mesh_peer_is_listed_after_a_patient_retry` and
`a_local_endpoint_is_still_refreshed_inline`; live readiness samples on the
relayed daemon.
