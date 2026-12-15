# Extract call sessions and voice turns (#1127)

worktree: factory/1127-extract-call-session-reservation-9d3d86
date: 2026-12-15
time: 06:26 UTC
agent: codex-rt (codex) on rt-server-2
type: refactor
area: platform/ocean-os/crates/ocean-daemon

Moved the runner, reservations, lease cleanup and admission/finish functions
into private calls.rs. AppState, BusSink, orchestration and tests stay in main.rs.
Recorded the extraction boundary and rollback in the mission and manifest.

Validation passed under platform/ocean-os with separate locked ocean-daemon
test filters call_runner_, call_session_ and router_contract_ (158 current
routes), plus call_session_ with livekit-tap. Separate locked daemon checks
passed for livekit-tap and deepgram-stt using scratch-local GLib development
files. Touched-file rustfmt, git diff --check and cargo xtask docs-check passed.
No live provider calls. Full daemon and workspace checks remain with CI.
