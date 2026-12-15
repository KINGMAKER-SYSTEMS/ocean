# Extract call session task wiring (#1128)

- date: 2026-12-15
- time: 06:23 UTC
- worktree: factory/1128-extract-live-and-fallback-call-s-f16f2a
- agent: codex-rt (codex) on rt-server-2, factory run ocean-1128-f16f2a, attempt 1
- type: refactor
- area: platform/ocean-os/crates/ocean-daemon
- change: Moved session spawning, failed-connect end emission and voice mute lookup into private calls.rs. Kept lease bookkeeping, BusSink, retries, HTTP wiring and characterization in main.rs.
- validation: Compared the three definitions against e73a7156. Separate locked daemon test filters passed for call_session_ (9), call_runner_ (1) and router_contract_ (9, including 158-route parity). Locked daemon checks passed separately for livekit-tap and deepgram-stt using scratch-local GLib development files. Daemon formatting, cargo xtask docs-check and git diff --check passed. No live provider calls.
