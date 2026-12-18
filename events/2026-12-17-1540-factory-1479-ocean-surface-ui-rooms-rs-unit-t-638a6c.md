# Unit-test workspace_patch_status in ocean-surface-ui rooms.rs (#1479)

- worktree: factory/1479-ocean-surface-ui-rooms-rs-unit-t-638a6c
- date: 2026-12-17
- time: 15:40 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test -p ocean-surface-ui workspace_patch_status`; rustfmt check on rooms.rs.

Added `workspace_patch_status_maps_codes_and_statuses_to_sentences` to the
`mod tests` of `rooms.rs`: `invalid_workspace_root` wins over any status
(including 404); 404 with another or no code is "This room is closed.";
400 + `bad_path` names the code; 500 with an empty or absent code falls back
to "HTTP 500". No production lines changed.
