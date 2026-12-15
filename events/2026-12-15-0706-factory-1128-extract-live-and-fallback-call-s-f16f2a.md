# Reconcile call session wiring with LiveKit room tokens (#1128)

- date: 2026-12-15
- time: 07:06 UTC
- worktree: factory/1128-extract-live-and-fallback-call-s-f16f2a
- agent: codex-rt (codex) on rt-server-2, factory run ocean-1128-f16f2a, attempt 2
- type: conflict resolution
- area: platform/ocean-os/crates/ocean-daemon
- change: Combined the token and session definitions in calls.rs, retained both parent imports and reconciled the daemon index and mission.
- validation: Compared both definition blocks byte for byte with the respective conflict sides. Locked daemon test filters passed for call_session_ (9 default and 9 with livekit-tap), call_runner_ (1), router_contract_ (9), token_handler_ (6), call_room (11) and publish_ (8). Locked livekit-tap and deepgram-stt checks, daemon formatting, docs-check and git diff --check passed.
