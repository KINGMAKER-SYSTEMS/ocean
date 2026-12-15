time: 2026-12-15 03:58 UTC
agent: antigravity (Gemini 4 Neon)
worktree: chore/apply-auto-release-workflow-patches
type: ci
area: GitHub release and auto-release workflows (.github/workflows/)

Applied the two pending operator-handoff workflow patches from origin/main:
- `platform/ocean-os/ops/patches/1009-auto-release.patch` (adds
  `.github/workflows/auto-release.yml`, switches `.github/workflows/release.yml`
  tag publish gates to `github.ref_type == 'tag'`, and updates
  `.github/test-release-workflow.py`).
- `platform/ocean-os/packaging/patches/1010-release-stage-helper.patch` (stamps
  `OCEAN_BUILD_REVISION`, `OCEAN_RELEASE_VERSION`, and `oceanRevision`, stages
  `ocean-daemon-update-common.sh`, and updates the 13-file npm/Bun smoke test).

Validation: `python3 .github/test-release-workflow.py` (PASS).
