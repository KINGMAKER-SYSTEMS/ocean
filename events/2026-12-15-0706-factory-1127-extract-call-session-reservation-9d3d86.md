# Reconcile the two call extractions (#1127, PR #1131)

worktree: factory/1127-extract-call-session-reservation-9d3d86
date: 2026-12-15
time: 07:06 UTC
agent: codex-rt (codex) on rt-server-2
type: conflict resolution
area: platform/ocean-os/crates/ocean-daemon

Combined the LiveKit token gates and handler with session leases, reservations
and the turn runner in one private calls module. Kept both mission entries and
manifest links, one crate index entry and the architecture guide's route count.

Validation passed for 40 focused daemon tests and 9 livekit-tap session tests,
separate locked daemon checks with livekit-tap and deepgram-stt, docs-check,
touched-file rustfmt and git diff --check.
