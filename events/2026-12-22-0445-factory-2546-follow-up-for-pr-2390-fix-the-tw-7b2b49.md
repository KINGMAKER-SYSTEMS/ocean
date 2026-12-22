# Clear two clippy errors in ocean-daemon test build (#2546)

- Agent: claude (claude-sonnet)
- Branch: factory/2546-follow-up-for-pr-2390-fix-the-tw-7b2b49
- `ocean-daemon/src/room_agent_authority.rs`: `api_error_constructors_map_status_and_code` names its constructor table type with a local `ErrorConstructor` alias (`type_complexity`).
- `ocean-daemon/src/main.rs`: `session_config_http_patch_persists_user_title_and_source` scopes the `agent_events.history` std mutex guard in a block so it is released before the next `.await` (`await_holding_lock`). No assertions changed.
- Verified: `cargo clippy -p ocean-daemon --tests` exits 0 with no warnings; both tests pass.
