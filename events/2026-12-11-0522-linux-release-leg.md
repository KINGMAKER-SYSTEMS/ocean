# Add linux-x86_64 release leg

- date: 2026-12-11
- time: 05:22 UTC
- agent: ocean (Ocean agent) on linux
- worktree: linux-release-leg
- type: feature
- area: .github/workflows/release.yml, platform/ocean-os/packaging/generate-license-inventory.sh

## Change

Release v0.2.2 shipped only `ocean-macos-arm64.tar.gz`, so Linux machines had
no release artifact and had to compile for 30+ minutes. Add a read-only
`validate-linux` job that builds the same release binaries the macOS leg
packages (`ocean-tui` -> `ocean`, and `ocean-daemon`) on `ubuntu-22.04` so the
artifact runs on glibc 2.35 (Ubuntu 22.04+), assembles
`ocean-linux-x86_64.tar.gz` plus its `.sha256` under the same nine-file
contract, and uploads a validated artifact. The `publish` job now `needs` both
legs, downloads and digest-verifies the linux artifact beside the macOS one,
and attaches both tarballs to the GitHub Release. The macOS leg is unchanged:
`generate-license-inventory.sh` gained `OCEAN_LICENSE_DIST`/`OCEAN_LICENSE_TARGET`
env overrides whose defaults reproduce the previous macOS header byte-for-byte.

## Validation

- `python3 .github/test-release-workflow.py` — PASS (existing asserts preserved;
  10 new asserts cover the linux leg: ubuntu-22.04 baseline, same cargo build,
  tarball + sha256 staging, x86_64 cargo-about, publish `needs` and asset attach).
- `bash -n platform/ocean-os/packaging/generate-license-inventory.sh` — PASS.
- `python3 -c "import yaml; yaml.safe_load(...)"` on release.yml — PASS (jobs:
  validate, validate-linux, publish, windows-probe, windows-surface-probe,
  windows-native-probe, desktop-candidate).
- `actionlint` not available on this box; hosted build establishes success.

No tag or release was created. To exercise without publishing: run the release
workflow via `workflow_dispatch` (no inputs) — it runs `validate` and
`validate-linux` and uploads both artifacts, and never reaches `publish`
(that job is gated on `github.event_name == 'push'`). A real release publishes
only on a stable `vMAJOR.MINOR.PATCH` tag contained in `main`.
