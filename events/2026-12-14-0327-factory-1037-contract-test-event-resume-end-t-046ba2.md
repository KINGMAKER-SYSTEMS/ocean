time: [03:27 UTC] [2026-12-14]
agent: [ocean-antigravity] [factory run ocean-1037-046ba2, attempt 1]
worktree: [factory/1037-contract-test-event-resume-end-t-046ba2]
type: [test]
area: [ocean-daemon] [ocean-surface-proxy]

Issue #1037. Add a cross-layer end-to-end event-resume contract test in
`platform/ocean-os/crates/ocean-daemon/tests/event_resume_proxy_e2e.rs` that
runs the real `ocean-daemon` binary (disposable state directory, ephemeral
loopback port) behind the real `ocean-surface-proxy` production router
(`ocean_surface_proxy::build_contract_test_app`), with a local loopback Chat
Completions stub as the LLM upstream.

The test exercises all four resume invariants without mocked daemon or proxy
counterparts:
- Mid-stream disconnect and reconnect through the proxy with `Last-Event-ID`
  replays missed frames for the target session with no missing or duplicated
  frames across the seam.
- Interleaved turns from a second session never cross the scoped stream, live
  or replayed.
- An unknown `Last-Event-ID` anchor yields the real daemon's `event: error`
  `reset_required: true` (`anchor_unavailable`) gap frame with real ring bounds
  verbatim ahead of live delivery.
- The product feed stays session-scoped and never uses `?all=1`, checked both
  on the wire (an unscoped `/v1/agent/events` connection through the proxy
  receives zero session frames) and against `ocean-surface-ui` production code.

Expose `build_contract_test_app` via a `[lib]` target (`test = false`) on
`apps/ocean-surface/crates/ocean-surface-proxy` and wire it as a test-only
`[dev-dependencies]` entry in `ocean-daemon` so the contract test runs under
the existing `Build Ocean` CI `cargo test --locked -p ocean-daemon` gate. Keep
all existing fake-daemon proxy tests in `src/tests/sse_resume.rs` intact, check
off the corresponding `Ocean Observatory` item in `platform/ocean-os/ROADMAP.md`,
and update the owning `ocean-daemon` and `ocean-surface` devlogs.

Validation using this run's scratch Cargo home, target, and temporary
directories with `RUSTC_WRAPPER=`:

From `platform/ocean-os`:
- `cargo test --locked -j 4 -p ocean-daemon --test event_resume_proxy_e2e`
  passed (1 passed, 0 failed).
- `cargo clippy --locked -j 4 -p ocean-daemon --test event_resume_proxy_e2e --no-deps -- -D warnings`
  passed.
- `cargo xtask docs-check` passed (32 packages, 182 active Markdown files, 264 local links).
- `cargo fmt --all -- --check` passed.

From `apps/ocean-surface`:
- `cargo test --locked -j 4 -p ocean-surface-proxy` passed (87 passed, 0 failed,
  including all existing `sse_resume` fake-daemon tests).
- `cargo clippy --locked -j 4 -p ocean-surface-proxy --all-targets -- -D warnings`
  passed.
- `cargo build --locked -j 4 -p ocean-surface-proxy` passed.
- `cargo fmt --all -- --check` passed.
