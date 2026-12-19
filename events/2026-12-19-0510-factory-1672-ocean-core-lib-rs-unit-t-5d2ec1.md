# ocean-core lib.rs unit tests for PromptResponse::failure_message and RoomAgentRunState::is_parked (#1672)

- worktree: factory/1672-ocean-core-lib-rs-unit-test-prom-5d2ec1
- date: 2026-12-19
- time: 05:10 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1672-5d2ec1, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-core
- validation: `cargo test --locked -p ocean-core --lib` passed (77 passed, 0 failed), including the three new tests; `cargo clippy --locked -p ocean-core --tests` exited 0 with no warnings; `cargo fmt -p ocean-core -- --check` passed.

Test-only change: added a `failure_response` helper plus three unit tests in the `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-core/src/lib.rs` calling `PromptResponse::failure_message` and `RoomAgentRunState::is_parked` directly — `failure_message` returns `terminal_error` when set (even with non-empty stderr), falls back to `stderr` when it is None, and returns "" when both are empty; `is_parked` is true only for `AwaitingReply` (and `AwaitingReply` is not terminal), false for every other `RoomAgentRunState` variant. No production code changed.
