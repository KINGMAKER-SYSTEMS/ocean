time: 2026-12-15 07:35 UTC
agent: codex-rt (codex)
worktree: factory/1126-extract-call-demo-outbound-diali-8d746f
type: conflict resolution
area: Ocean OS daemon call HTTP adapters (#1126, PR #1132)

Combined main's LiveKit token gates, session leases and isolated voice runner
with the demo, outbound and webhook handlers in calls.rs. Kept the session
registry, task setup, persistence and routes in main.rs. Updated the daemon
devlog, mission and HTTP adapter manifest to reflect both extractions.

Validation: 40 focused default tests and 10 livekit-tap tests passed.
Definition comparison, formatting, marker and whitespace checks passed.
Denied-warning daemon Clippy remains blocked by existing diagnostics,
including unused room mail dispatch types and room attachment casts.
