date: 2026-12-03
time: 03:35 EST (2026-12-03T08:35Z)
agent: codex
worktree: factory/417-omp-mp07-fence-steering-to-the-e-8b779b
type: implementation
area: ocean-agent, ocean-daemon, OMP MP07

Issue #417 adds `expected_turn_id` to the existing steering POST. The runtime
compares the turn ID and enqueues under the steering registry lock. The daemon
records the accepting inbox's turn ID under the outcome ledger lock through
enqueue. Text-only requests retain their wire behavior, including the existing
text and queue limits.

Provenance: this extends Ocean's steering from
`d6cfa34bca613119ff6c068ac71ffbbecabec2b5` and the daemon's #148 ledger at
`3aa368ac`. The historical turn-scoped approach at
`ec64d2233aafa4a260d83012e03fd770881d93d5` was inspected. The named uncommitted
candidate on `feat/omp-native-multiplayer` was unavailable in this working copy.
The OMP port map and audited OMP revision
`03c48d073bd4849726cc14750b5aecfa310bdf26` from Ocean OS `NOTICE.md` provide
program context. This implementation uses Ocean code and adds no donor source
or dependencies.

Independent source race review covered Rust diff
`d09514e9602b856516a27843910dd3cab5dc41e8` and found no blocking issues. The
review checked turn identity, registration replacement, inbox close, and ledger
ordering against delivery and settlement.

Validation from `platform/ocean-os`:

- `cargo test --locked --offline -p ocean-agent --lib steering_` passed 2 tests.
- `cargo test --locked --offline -p ocean-daemon --bin ocean-daemon -- tests::steer_ tests::session_detail_splits_live_from_finished_and_exposes_steering --test-threads=1` passed 5 tests.
- `cargo clippy --locked --offline -p ocean-agent -p ocean-daemon --no-deps` completed with warnings in untouched code.
- `cargo fmt -p ocean-agent -p ocean-daemon -- --check` reported an existing formatting difference in the daemon's model-list test. The changed files' formatting differences match `HEAD`.
- `cargo run --locked --offline -p xtask -- docs-check` and `git diff --check` passed.

Multiplayer clients still need to send the acknowledged turn ID to a daemon
that supports the field. Factory PR checks and rollout are separate gates.
