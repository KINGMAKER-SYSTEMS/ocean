time: [15:48 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-308-370f18, attempt 3]
worktree: [factory/308-tui-global-event-stream-reconnec-370f18]
type: [fix]
area: [ocean-tui]

Issue #308, PR #574. Resolved the global SSE conflict by using main's
byte-buffered frame reader with the PR's Last-Event-ID replay and permission
reconciliation on reconnect or subscriber lag. The regression test splits a
UTF-8 character across chunks and checks the replay cursor and lag handling.

Validation from `platform/ocean-os` with Rust 1.97.0 and cached locked archives:

- `cargo test --locked --offline -j 8 -p ocean-tui --bin ocean-tui -- shell::client::tests::global_permission shell::client::tests::sse_frame_keeps_split_utf8_bytes` passed all three selected tests.
- `cargo clippy --locked --offline -j 8 -p ocean-tui --all-targets --no-deps -- -D warnings`, `cargo check --locked --offline -j 8 -p ocean-tui`, and `cargo build --locked --offline -j 8 -p ocean-tui --release` passed.
- Rustfmt passed for `client.rs`. `cargo fmt --check -p ocean-tui` flagged existing formatting in `shell/slash.rs`.
