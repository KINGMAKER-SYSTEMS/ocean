time: [15:03 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-309-6bb2c7, attempt 1]
worktree: [factory/309-room-sse-access-and-read-cursor-6bb2c7]
type: [fix]
area: [ocean-daemon] [persistent-room SSE]

Issue #309. Room access and read-cursor tails filter other rooms' wake hints
before taking the room store lock. Relevant wakes and broadcast lag check room
openness without loading the roster or transcript. The regression checks both
wake buses and confirms the room's own access wake still ends both closed-room
tails. The access lag test recovers the durable projection after an overflow
caused entirely by other rooms' hints.

Validation from `platform/ocean-os` on macOS with lockfile-verified cached
archives and debug info disabled:

- `cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon -- room_projection_tails_check_openness_only_on_relevant_wakes merged_sse_access_ room_read_cursor_tail_ room_events_http_cursor_tail_survives_connecting_and_emits_on_live_without_reconnect --test-threads=1` passed all six focused tests after two temporary test compilation fixes. The branch baseline calls a test-only `PromptControl::room_reader_tool_names` across crates and omits `.await` on `wait_for_turn_capture("helper")`. Both temporary fixes were reverted.
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/persistent_rooms.rs` passed. `cargo fmt -p ocean-daemon -- --check` reported an existing `main.rs` formatting difference.
- `cargo build --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon` passed on the final checkout.
- `cargo clippy --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon --no-deps` passed with six existing daemon warnings. The same command with `-- -D warnings` failed on those warnings.
- `git diff --check` passed.
