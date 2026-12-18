# ocean-tui shell/components/board.rs: unit-test BoardRow::from_message clock choice

- worktree: factory/1565-ocean-tui-shell-components-board-ad6f31 (off origin/main 8f8ddb4e)
- date/time: 2026-12-18 05:33 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui

- Added two unit tests to the `tests` module of `crates/ocean-tui/src/shell/components/board.rs` that call `BoardRow::from_message` directly, pinning its clock-choice rule:
  - `from_message_without_federation_uses_pending_local_seq`: a local-only `RoomMessage` (`federated: None`, seq 7) yields `EventClock::Pending(7)`.
  - `from_message_with_federation_uses_confirmed_global_sequence`: federated `global_sequence` 42 yields `EventClock::Confirmed(42)` even though the room seq (99) is larger, so federated metadata wins regardless of seq.
  - Both also assert `author_id` and `body` are copied verbatim; shared `federated_meta`/`room_message` fixtures build the `ocean_core::RoomMessage` inputs.
- Extended the board validation line in `crates/ocean-tui/AGENTS.md` to name the new coverage.
- Validation:
  - `cargo fmt --check -p ocean-tui`: clean
  - `cargo test --locked -p ocean-tui --bin ocean-tui shell::components::board::tests`: 10 passed
  - `cargo test -p ocean-tui from_message`: 2 passed
