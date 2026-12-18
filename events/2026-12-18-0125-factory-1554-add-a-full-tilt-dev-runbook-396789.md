# Add a full-tilt dev runbook (#1554)

- worktree: factory/1554-add-a-full-tilt-dev-runbook-for-396789
- date: 2026-12-18
- time: 01:25 UTC
- agent: ocean-antigravity-claude (Ocean antigravity/claude-opus-5-5-high)
- type: docs
- area: docs
- validation: docs-only; relative links and every command and path in the
  runbook checked against `.github/workflows/ci.yml`, `.github/build-scope.py`,
  `platform/ocean-os/Cargo.toml` and `apps/ocean-surface/Cargo.toml`.

Added `docs/FULL_TILT_RUNBOOK.md`: the floor's operating model for Ocean, the
crate groups, the unit-test program, the CI seats and the build-only CI
contract, plus an operator checklist. Indexed it in `docs/AGENTS.md`. Fleet-side
scheduling is outside this repository and is not described.
