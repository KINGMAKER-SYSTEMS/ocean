# ocean-extension lib.rs: unit-test validate_service_events (#1534)

- worktree: factory/1534-ocean-extension-lib-rs-unit-test-73ad6a
- date: 2026-12-17
- time: 22:43 UTC
- agent: qwen4 (codex qwen4-35b-a3b) on studio
- type: test
- area: platform/ocean-os/crates/ocean-extension
- validation: `cargo test -p ocean-extension validate_service_events` from
  platform/ocean-os; the four new tests call the private validator directly
  and pass.

Added four unit tests in the existing `#[cfg(test)] mod tests` of
`crates/ocean-extension/src/lib.rs`, calling `validate_service_events`
directly: empty list and the full ten-event allowlist are Ok; unknown event
`turn_exploded` returns `InvalidServiceEvent` carrying the service id and
value; repeated allowed event (`turn_started` twice) returns
`InvalidServiceEvent` with value `turn_started`; wrong case (`Turn_Started`)
is rejected. Test-only change, 53 added lines, no production code touched.
