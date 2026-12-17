# Unit-test the room enum TEXT codecs, parse_ts and synchronous_label in ocean-store (#1441)

- worktree: factory/1441-ocean-store-lib-rs-unit-test-the-b261a2
- date: 2026-12-17
- time: 14:19 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-store
- validation: `cargo test --locked -p ocean-store --lib -- kind_round_trips_every_variant
  artifact_state_accepts parse_ts_normalises synchronous_label_names room_codecs_reject`
  (7 passed) and `cargo clippy --locked -p ocean-store --all-targets -- -D warnings` clean,
  run from platform/ocean-os.

Added seven unit tests to the `#[cfg(test)]` module of `ocean-store/src/lib.rs`. Every
variant of `RoomArtifactKind`, `RoomParticipantKind` and `RoomMessageKind` round-trips
through its `encode_`/`decode_` TEXT codec; `decode_artifact_state` accepts "open"/"done"/
"dropped" and round-trips through `encode_artifact_state`; a shared helper asserts each
decoder (and `parse_ts`) returns `RoomStoreError::Encode` naming the bad value for unknown,
plausible-but-unstored, and empty strings; `parse_ts` normalises +05:30/-08:00 offsets to
UTC instants and rejects "not-a-date"; `synchronous_label` maps 0..=3 to off/normal/full/
extra and other levels to their number. No production lines changed; the crate devlog's
`--lib` coverage bullet now lists the new areas.
