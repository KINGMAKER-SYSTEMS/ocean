# Add a service room member (#1366)

- worktree: factory/1366-add-a-service-member-so-a-room-c-a26da0
- date: 2026-12-17
- time: 04:00 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-core, ocean-store, ocean-daemon, ocean-agent

Added `RoomParticipantKind::Service`: a local room member owned by a human,
capped at 8 per owner per room, posting under its own id, never convened and
never read as a trigger. Fixed the red Build (non-exhaustive matches for
`Service` and `ServiceCapReached`, a mangled comment line) and skipped trigger
evaluation for service-authored rows. No Bedrock or federation change.

Validation: `cargo test -p ocean-daemon --bin ocean-daemon service_member`; `cargo test -p ocean-store service`; `cargo test -p ocean-agent room_history`; `cargo fmt --check`.
