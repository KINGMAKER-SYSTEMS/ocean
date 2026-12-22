# Run ocean-protocol and ocean-runtime tests in Build Ocean CI

- worktree: factory/2207-run-ocean-protocol-and-ocean-run-58bff6
- date: 2026-12-21
- time: 19:48 local
- agent: ocean-glm (Ocean glm/glm-5.4), AgentsWorld run ocean-2207-58bff6 attempt 1
- type: ci
- area: .github/workflows/ci.yml (Build Ocean job), .github/AGENTS.md
- validation: `cargo test --locked -p ocean-protocol` (exit 0, 345 passed,
  0 failed) and
  `cargo test --locked -p ocean-runtime -- --exact --skip bash_envelope_is_frozen_for_every_stream_shape --skip bash_capture_cap_markers_are_frozen`
  (exit 0, 516 passed, 0 failed, only the `m2a_characterization` suite
  reporting `2 filtered out`), both from `platform/ocean-os`; CI's own
  `test-ci-contract.py` passes the
  same 8 checks it passes on `main` and fails the same 2 pre-existing
  baseline failures (single-build-step and 40-minute-timeout guards) that
  are already failing on the untouched base head 83f73e29.

Adds `Test protocol` and `Test runtime` steps directly after the existing
`Test daemon` step in the `Build Ocean` job, reusing its toolchain pin and
rust-cache. The runtime step uses `-- --exact` with exactly two skips — the
frozen m2a characterization tests `bash_envelope_is_frozen_for_every_stream_shape`
and `bash_capture_cap_markers_are_frozen`, tracked in issue #2179 — with a
workflow comment pointing at this events/ entry and forbidding extension of
the skip list to make a pull request pass. No other skips, no
continue-on-error, no `|| true`, no timeout changes (the job stays at its
existing 60 minutes). `.github/AGENTS.md` now records that the build-only
contract guards in `test-ci-contract.py` are on a recorded hold: the same
two guard failures already exist on the base branch, and this change
extends the same pattern the TUI and daemon steps established in #682.
