# Reconcile call HTTP handlers with session task wiring (#1128)

- date: 2026-12-15
- time: 07:48 UTC
- worktree: factory/1128-extract-live-and-fallback-call-s-f16f2a
- agent: codex-rt (codex) on rt-server-2, factory run ocean-1128-f16f2a, attempt 4
- type: conflict resolution
- area: platform/ocean-os/crates/ocean-daemon and platform/ocean-os/docs
- change: Kept the HTTP handlers and live and fallback session tasks together in calls.rs. Retained router wiring, registry, sink and tests in main.rs. Reconciled the ownership notes and manifests.
- validation: Compared handlers and task bodies against main. Locked daemon filters passed for call_session_ (9 serially per default and livekit-tap build), call_runner_ (1), router_contract_ (9), call_demo_ (1), call_place_ (3), room_started_on_ (1), room_finished_on_ (2), token_handler_ (6), call_room (11) and publish_ (8). Both feature checks (livekit-tap and deepgram-stt), scoped rustfmt, docs-check, conflict marker and whitespace checks passed.
