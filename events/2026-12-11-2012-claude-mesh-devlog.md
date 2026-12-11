# #755, #758 — Studio mesh: preserved agent and native mesh provider

- date: 2026-12-11
- time: 20:12 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/mesh-devlog (records claude/oceanmesh-preserve #755 and claude/mesh-provider #758)
- type: feature + devlog
- area: tools/oceanmesh; platform/ocean-os providers, protocol, agent and daemon model catalog

#755 preserves the Mac Studio's `oceanmesh.py` agent, its fake Bedrock and
README under `tools/oceanmesh/`, verbatim apart from a placeholder Bedrock
host. It had no remote before.

#758 adds a keyless `mesh` provider so any daemon can pick and run models
served on another tailnet machine. `OCEAN_MESH_PEERS` names the peers; their
OpenAI-compatible listings become `mesh/<wire id>@<peer>` picker routes, and
turns run locally with tools while only the completion goes to the peer. One
daemon sends a peer model one request at a time. An unreachable peer's models
stay listed as unavailable; mesh sessions never fall back to a hosted model.
This entry and the crate devlog contracts were missed in both PRs and are
recorded here.

Validation: `cargo test -p ocean-providers` (99, nine mesh), protocol
`-- mesh keyless`, and CI Build Ocean on #758 including the daemon's
`model_catalog_lists_mesh_peer_models_and_selects_them_with_their_peer` and
the two discovery fixtures for offline and never-reached peers. A smoke run of
`oceanmesh.py` against `fake_bedrock.py` covered init, agent, ps and send.
