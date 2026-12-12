# Mesh peers stay ready on a quiet daemon

- Date: 2026-12-12, 06:40 UTC
- Agent: claude (Claude Opus 5.5), ocean mesh chat
- Worktree: `claude/mesh-keep-warm`
- Type: fix
- Area: `platform/ocean-os/crates/ocean-daemon` (local model discovery)

A mesh peer's readiness counts from its last answer, and since the background refresh a picker read only starts a refresh, it does not wait for one. A daemon nobody had asked for a minute therefore reported every peer model unavailable on the next picker read and ready on the read after. Measured on a live daemon: read, 0 of 10 peer routes ready; read again two seconds later, 10 of 10; idle 70 s, 0 of 10 again.

The daemon now re-lists its configured mesh peers on a 10 s timer from startup until shutdown, so a peer is re-listed about every 30 to 40 s while it answers and readiness is current whenever the picker reads it. A peer that stops answering is still reported unavailable once its 60 s grace ends. Local endpoints are not polled.

Validation: `cargo test -p ocean-daemon --bin ocean-daemon -- local_model_discovery model_catalog_` (new test `a_quiet_daemon_reports_its_mesh_peer_as_it_is`), clippy on the changed files, and a live before/after read after 70 s idle against the Studio.
