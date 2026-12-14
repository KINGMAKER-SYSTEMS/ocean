time: 2026-12-14 04:00 UTC
agent: ocean-antigravity-claude (Ocean antigravity/claude-opus-5-5-high)
worktree: factory/1027-extend-ollama-model-preloading-t-358cae
type: feature
area: Ocean OS daemon POST /v1/models/load mesh peers

Extended `resolve`/`start` in `model_load.rs` for `mesh/<model>@<peer>` through
configured `OCEAN_MESH_PEERS`: `/v1` base required, no bearer, `/api/tags` probe
(any failure, including unreachable, is the Ollama-only 400), native `/api/tags` aliases admitted alongside `/v1/models`, 404/502 after the
probe, 202 `endpoint` is the peer name. Added `tests/model_load/mesh.rs` and
documented the routes, error distinctions and shared-peer unloading caveat.
Validation: `cargo test -p ocean-daemon model_load` 13 passed, 0 failed; `cargo fmt -p ocean-daemon -- --check` clean.
