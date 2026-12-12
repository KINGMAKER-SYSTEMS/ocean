# Restore authorized automatic build-only CI (#712)

- date: 2026-12-11
- time: 07:37 UTC (02:37 America/New_York)
- agent: Codex, implementation worker
- worktree: codex/issue712-build-only-ci-dec11
- type: workflow
- area: automatic GitHub Actions and owning devlog

Canonical e61e78179c5549055c5271cb886a2dea4ce6cbe6 added broad automatic
TUI/daemon test suites, daemon test skips, and a longer build timeout despite
the standing user and root build-only contract. Restore ci.yml byte-for-byte
to its immediate pre-change version at 93f01c9ae37d598853f3742bbbd36115e9b87a2f.
Build Ocean returns to its 40-minute bound. Scope selection, both real build
jobs, locked compilation, Surface outputs, permissions and cancellation remain.

Align .github/AGENTS.md with the governing instruction: automatic suites and
skip lists are disallowed even when embedded inside a build job. Targeted local
behavior verification remains required as appropriate. Unrelated release
contracts, manual release probes, runtime test fixes and historical event files
remain unchanged.

## Verification

- Focused source comparison confirms ci.yml exactly matches pre-PR682 bytes.
- Final-head checks after this immutable entry: existing actionlint on ci.yml,
  existing seven build-scope tests, staged diff checks, and path/preservation
  comparison. Results are retained in the external verification receipt.
- Devlog pass updates only the owning .github contract; child index is unchanged.

Independent exact-head review, actual required hosted builds, and maintainer
approval remain necessary. No protection, billing, release or live-service
change is included; no merge, deployment or live acceptance is claimed.
