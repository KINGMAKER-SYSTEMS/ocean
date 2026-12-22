# CI runs every daemon test, and script tests cannot race a fork on Linux

- worktree: ci/test-agent-provider-surface
- date: 2026-12-22
- time: 09:49 UTC
- agent: Claude Opus 5.6
- type: gh-actions
- area: .github/workflows/ci.yml, .github contract tests, ocean-agent, ocean-protocol and ocean-daemon tests
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-daemon` (1598 passed, 0 failed, 1 ignored, none skipped); `cargo test --locked -p ocean-agent -p ocean-runtime -p ocean-protocol -p ocean-providers` (1840 passed, 0 failed, 3 ignored). `actionlint`, `test-ci-contract.py`, `test-build-scope.py`, `test-release-workflow.py` and `cargo xtask docs-check` pass. The first version of this branch passed both hosted build jobs; this commit has not run there yet.

Follow-up to this branch's 09:08 entry. The last five skipped daemon tests are enabled, so no suite in CI skips a test. Three of them already run in an isolated child process, one only scans source files, and the SSH argument test no longer writes its own stub. The pull request's hosted run is their first Linux proof.

Eleven tests wrote a shell script and ran it at once, which on Linux can fail when another test forks at that moment. The five native CLI tests in ocean-protocol now take turns, the three Stop hook tests in ocean-agent run their script through `/bin/sh`, and a child process writes the stub for the three SSH tests in ocean-daemon. What they assert is unchanged.

`test-ci-contract.py` now requires each test command to match exactly and rejects a conditional step. Before, it missed a filter on the daemon suite or a step that was switched off. Four documents that still called root CI build-only are corrected.
