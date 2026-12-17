# Unit-test parse_policy / serialize_policy round-trip in ocean-store lib.rs (#1404)

- worktree: factory/1404-ocean-store-lib-rs-unit-test-par-72425a
- date: 2026-12-17
- time: 11:47 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-store
- validation: `cargo test --locked -p ocean-store policy` — 7 passed (4 new), 0 failed; `cargo fmt -p ocean-store -- --check` clean

Added four tests to ocean-store's existing `#[cfg(test)]` module, the first to
call the hand-rolled `RoomTriggerPolicy` encoder/decoder by name:
`encode_and_decode_policy_none_is_none` (None maps to Ok(None) both ways),
`policy_round_trips_each_flag_and_schedule` (decode_policy(encode_policy(p))
== p for the default, each boolean alone, all on, and on_schedule plain plus
a cron string containing `"`, `,` and `\`; also pins that a schedule-less
policy omits the on_schedule key), `parse_policy_ignores_unknown_fields_and_
defaults_missing_ones` (empty/whitespace objects and absent fields keep
`RoomTriggerPolicy::default()`, unknown fields ignored, non-`true` booleans
read false), and `parse_policy_rejects_non_objects_and_fields_without_colons`
(errors for `""`, `[1,2]`, `"policy"`, `null`, `42`, `{`, and colon-less
fields). All round-trips held against today's encoder/decoder; no production
lines changed.
