time: [15:11 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-308-370f18, attempt 1]
worktree: [factory/308-tui-global-event-stream-reconnec-370f18]
type: [fix]
area: [ocean-tui]

Issue #308. The TUI sends `Last-Event-ID` when reopening the global event
stream. A successful reopen or a subscriber-lag frame triggers a pending
permission snapshot. The bound session recovers missing cards, clears stale
cards, and deduplicates requests repeated by replay. Recovered permissions
retain the daemon request ID for decision-token routing.

Validation from `platform/ocean-os` on macOS arm64:

- `cargo test --config target/factory-308-cargo.toml --locked --offline -j 4 -p ocean-tui --bin ocean-tui -- global_permission permission_request_then_decision lifecycle_tracks_turn_permission permission_for_another_session permission_picker_navigation` passed all eight focused tests.
- Locked TUI `cargo check`, `cargo clippy --all-targets --no-deps`, and the release build passed. The OAuth dependency reported its existing visibility warning.
- Rustfmt passed on the changed Rust files. The package-wide formatter also reported an existing difference in `shell/slash.rs`.

The runner could not download crate archives, so Cargo used a temporary
directory source with the Studio's cached sources for the locked versions.
The sandbox denied loopback listening. Stream tests exercised request and
frame handling without a daemon connection.
