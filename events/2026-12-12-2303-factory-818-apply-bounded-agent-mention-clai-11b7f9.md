time: [23:03 UTC] [2026-12-12]
agent: [codex-rt (codex)] [factory run ocean-818-11b7f9, attempt 1]
worktree: [factory/818-apply-bounded-agent-mention-clai-11b7f9]
type: [fix]
area: [ocean-os] [federated room mentions]

Issue #818 applies the stored room opt-in when confirmed Agent messages
mention locally bound targets. SQLite updates the consecutive agent-turn
count with the confirmed event, cursor and trigger claims. The sixth agent
message stops further mention claims until a verified Human message confirms.
The daemon still admits each claimed target through the existing mention
dispatcher.

Validation from `platform/ocean-os`:
- `cargo test --locked -j 2 -p ocean-store --lib ingest_` passed 12 tests.
- `cargo test --locked -j 2 -p ocean-daemon --bin ocean-daemon room_federation::tests::p2c_` passed 32 tests.
- The built store test binary passed 17 `room_profile::tests` tests.
- `cargo fmt -p ocean-store -p ocean-daemon -- --check` passed.
- `cargo clippy --locked -j 2 -p ocean-store -p ocean-daemon --bin ocean-daemon --lib --no-deps` passed with warnings.
