# Clear the `-D warnings` Clippy debt under the ocean-daemon build (#1551)

- worktree: factory/1551-follow-up-for-pr-1508-clear-the-7ecd37
- date: 2026-12-18
- time: 02:05 EST
- agent: ocean-antigravity-claude (factory run ocean-1551-7ecd37, attempts 1-2)
- type: fix
- area: platform/ocean-os/crates/ocean-oauth, ocean-agent, ocean-daemon
- validation: `cargo clippy --locked -p ocean-daemon --all-targets -- -D warnings` (clean,
  Rust 1.97.0) from platform/ocean-os; `cargo fmt --check` on the three crates; targeted
  `cargo test` filters for the touched modules, plus `router_contract_`,
  `longhouse_inspect_route_is_in_the_mounted_contract` and `hub_relay`.

`cargo clippy -p ocean-daemon --all-targets -- -D warnings` stopped at 38 lints in
`ocean-oauth`, `ocean-agent` and the daemon bin/test tree. Mechanical fixes
(needless borrows, `is_none_or`, `sort_by_key`, same-type casts/conversions, derived
`Default`, `type` aliases, an unused test binding/`mut`, moving `model_set` above the
test module). Wide-signature functions get `#[allow(clippy::too_many_arguments)]`, as
elsewhere in the tree. Dead code: removed the never-constructed `ArgKind::Text` and
`RegistryError::Missing`, the unused `GIT_STDERR_MAX_BYTES`, the unread
`AppState::longhouse_enabled` field (the router and `GET /` already share the boot
gate through `app_router`), and the unused `session::detail`; test-only helpers
(`session::load`, `project::save_all`, the `room_post_message` import) are now
`#[cfg(test)]`, as is `hub_relay::HUB_STREAM_PATH` (the router keeps the quoted
`"/v1/hub/model-stream"` literal: the router-contract parity tests parse quoted paths;
attempt 1 mounted the constant and broke them). The staged,
unwired approved-mail dispatch keeps its code under
`cfg_attr(not(test), expect(dead_code))`, so wiring it later surfaces the stale
expectation. `ChatGptIdClaims` is `pub(crate)` to match its verifier. No behavior change.

The oauth test `chatgpt_id_token_array_audience_without_client_is_rejected` failed
on this tree because the rejection displays as `InvalidAudience`; it now matches
"audience" case-insensitively. `ocean-agent`'s own lib-test tree (`--all-targets` on
that crate) still carries 5 lints outside this issue's scope.
