# A stuck local engine falls back to another local route

- date: 2026-12-13
- time: 02:15 UTC
- worktree: claude/project-thread-26by9q
- agent: Claude (claude-opus-5-5)
- type: feature
- area: platform/ocean-os (ocean-providers failover, ocean-agent)

The Studio's fast engine (oMLX behind the :8001 relay) hung on 12-12 evening. It
still listed its models, so `mesh/...@studio-fast` stayed in the picker, and every
chat sent to it waited out the stall timeout, retried, and failed. Local and mesh
routes are excluded from cross-provider failover so their history never reaches a
hosted model, which left no way to route around a stuck local engine.

`OCEAN_LOCAL_FALLBACK` lists local routes (Ollama, llama.cpp, mesh) a failed local
route moves to, through the existing pre-stream failover (once, only before any
output). The failed route itself, hosted entries and duplicates are skipped.
`fallback_candidates_for` takes the failed selection so mesh-to-mesh peers work.
Hosted routes keep their policy unchanged.

Test: `a_stuck_mesh_peer_falls_back_only_to_other_local_routes`.
