# Busy mesh peer stays ready; capabilities asked once per model

- date: 2026-12-11
- time: 22:02 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/mesh-busy-ready
- type: fix
- area: platform/ocean-os ocean-daemon local_model_discovery

Sampling a live daemon every 15 s showed every `@studio` route not ready in
9 of 69 samples (13%) while the Studio was up but generating: its Ollama took
1-2.3 s per `/api/show`, the 3 s refresh failed as a whole, and a failed
refresh marked the mesh peer unreachable.

A refresh now distinguishes an endpoint that did not answer its listing
(unreachable) from one whose capability lookups did not all complete
(unverified: last good listing stands, peer stays ready). Capabilities are
cached per endpoint, model id and listed `created` stamp, so steady-state
refreshes make no `/api/show` requests and late lookups still make progress.

Validation: `cargo test -p ocean-daemon --bin ocean-daemon -- local_model_discovery model_catalog_`
including `capabilities_are_asked_once_per_model` and
`a_busy_mesh_peer_keeps_its_models_ready`; live before/after readiness
samples on smaths-server.
