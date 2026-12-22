# Add soak harness core with silent-stall detection (stub model)

- worktree: factory/2218-add-soak-harness-core-with-silen-2e4d9c
- time: 02:50
- date: 2026-12-21
- agent: ocean-claude
- type: test
- area: platform/ocean-os/crates/ocean-daemon (tests/soak, tests/soak_faults.rs)
- issue: KINGMAKER-SYSTEMS/ocean#2218 (part of #2199, roadmap R5)

## Change

Soak harness core: the real `ocean-daemon` binary on an ephemeral loopback port
with a disposable state dir and a loopback Chat Completions stub. `FaultOutcome`
(`Resumed`, `Escalated`, `SilentStall`) is classified from `/v1/agent/events`
`Last-Event-ID` replay. `Fault` placeholders and a seeded virtual-second
`Schedule` (`OCEAN_SOAK_SECS`, `OCEAN_SOAK_INTERVAL_SECS`) inject one fault at a
time and a JSON report lists each outcome. The soak asserts zero `SilentStall`.
Real fault implementations are not part of this change.

## Validation

- `cargo test -p ocean-daemon --test soak_faults`: 6 passed (about 133s, the
  default 120s soak included).
- With the `assert_no_silent_stall` guard disabled, `frozen_session_fails_the_soak_assertion`
  fails ("did not panic as expected"); restored, it passes.
