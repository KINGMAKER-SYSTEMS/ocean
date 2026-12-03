time: [15:26 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-308-370f18, attempt 2]
worktree: [factory/308-tui-global-event-stream-reconnec-370f18]
type: [fix]
area: [ocean-tui]

Issue #308, review of PR #574. Hold early permission decisions with the
pending submit token. Release decisions for the confirmed request when either
the turn POST acknowledgement or its scoped start identifies the request.
Permission snapshots and settlement events discard stale decisions.

Validation from platform/ocean-os with the pinned Rust 1.97.0 toolchain and
locally cached locked dependencies:

- `cargo test --locked --offline -j 8 -p ocean-tui --bin ocean-tui -- global_permission permission_request_then_decision lifecycle_tracks_turn_permission permission_for_another_session permission_picker_navigation pre_ack_interrupt accepted_ack` passed all 12 selected tests.
- Locked offline TUI Clippy (all targets, no dependencies), check, and release build passed.
- `cargo build --locked --offline -j 8 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- Rustfmt passed for app.rs. The package formatter reported an existing difference in shell/slash.rs.
