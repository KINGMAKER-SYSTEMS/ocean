# Reconcile call task wiring with session ownership (#1128)

- date: 2026-12-15
- time: 07:37 UTC
- worktree: factory/1128-extract-live-and-fallback-call-s-f16f2a
- agent: codex-rt (codex) on rt-server-2, factory run ocean-1128-f16f2a, attempt 3
- type: conflict resolution
- area: platform/ocean-os/crates/ocean-daemon and platform/ocean-os/docs
- change: Kept token handling, reservations, leases and the isolated voice runner alongside fallback and live task wiring in calls.rs. Combined the #1127 and #1128 manifest and corrected ownership references.
- validation: Compared task bodies with main. Locked daemon filters passed for call_session_ (9 serially in each of default and livekit-tap), call_runner_ (1), router_contract_ (9), token_handler_ (6), call_room (11) and publish_ (8). Both livekit-tap and deepgram-stt checks, scoped rustfmt, docs-check and whitespace checks passed.
