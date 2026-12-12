# 781 propagate a daemon owner rename to federated rooms
- worktree: factory/781-propagate-a-daemon-owner-rename-4836f3
- Time: 2026-12-12 15:00
- Agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5), factory run ocean-781-4836f3 attempt 2.
- Type: feature
- Area: platform/ocean-os/crates/ocean-daemon (room_federation.rs, persistent_rooms.rs)
- `PUT /v1/me` now sends `PATCH /api/v1/operators/self` once per distinct Bedrock credential behind live federated rooms and mirrors the accepted name into the room snapshot roster. Network error, 5xx, 429 or 404 record a pending rename retried on the next reconnect; 400 is logged and dropped.
- Validation: `cargo test -p ocean-daemon --bin ocean-daemon owner_rename` and `me_put_renames` pass against a fake Bedrock; clippy and fmt clean on the touched files.
