# Mesh peer goes unavailable only after 60 s without a listing

- date: 2026-12-11
- time: 22:51 UTC
- agent: claude-code (Claude Opus 5.5)
- worktree: claude/mesh-offline-grace
- type: fix
- area: platform/ocean-os ocean-daemon local_model_discovery

After the busy-peer fix, a daemon on that build still showed every `@studio`
route not ready in 4 of 92 samples (15 s apart) over 25 minutes, against 6
of 92 on the previous build in the same window. Each time the Studio's
Ollama was loading or swapping a model and its `/api/tags` listing missed
the 1.5 s request timeout once; the next sample was ready again. A single
missed refresh marked the peer unreachable.

A mesh peer is now unreachable only when its listing has not answered for
`OFFLINE_AFTER` (60 s). One slow listing keeps the routes ready; a peer that
stays silent past the window still reports `ready: false` with its last good
listing, as before.

Validation: `cargo test -p ocean-daemon --bin ocean-daemon -- local_model_discovery model_catalog_`
including the new `a_peer_that_misses_a_refresh_stays_ready_until_the_grace_ends`;
live readiness samples on a tailnet daemon before and after.
