time:      [12:00] [12-27-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2802-daemon-metrics-count-room-federa-2e4169
type:      [feat]
area:      [platform/ocean-os/crates/ocean-daemon, platform/ocean-os/crates/ocean-store, platform/ocean-os/docs]

`/metrics` now has `ocean_room_federation_reconnects_total` (bumped where the bridge schedules a reconnect, kept on `Rooms` and rendered with the database times) and `ocean_room_outbox_oldest_pending_seconds{room}` (0 when empty). The outbox gains an additive `queued_at` column; the room-metrics projection moved from `ocean-store/src/lib.rs` into `room_metrics.rs`, so `file-size-limits.txt` for `lib.rs` falls to 22432. `docs/OPERATIONS.md` lists the room metrics instead of saying there are none. Validation: `cargo test --locked -p ocean-store --lib room_metrics`; `cargo test --locked -p ocean-daemon --bin ocean-daemon -- oldest_pending_age live_epochs_that_drop room_metrics_endpoint`.
_________________________________________________________________________________
