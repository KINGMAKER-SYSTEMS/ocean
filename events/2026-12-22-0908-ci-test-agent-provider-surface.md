# CI tests the agent loop, the providers and Surface

- worktree: ci/test-agent-provider-surface
- date: 2026-12-22
- time: 09:08 UTC
- agent: Claude Opus 5.6
- type: gh-actions
- area: .github/workflows/ci.yml, .github contract tests, ocean-agent test
- validation: with an empty `HOME` and no Ocean settings, on macOS: `cargo test --locked -p ocean-agent -p ocean-runtime -p ocean-protocol -p ocean-providers` (1821 passed, 0 failed, 3 ignored); `cargo test --locked -p ocean-surface-ui -p ocean-surface-proxy` (1530 passed); the workflow's `ocean-daemon` command with its five skips (1572 passed, 1 ignored); before the final rebase the daemon suite also passed with nothing skipped. `cargo check --tests --target x86_64-unknown-linux-gnu -p ocean-surface-ui`, `actionlint`, `test-ci-contract.py`, `test-build-scope.py`, `test-release-workflow.py` and `cargo xtask docs-check` pass. The new steps have not run on hosted Linux yet; the pull request's own checks are that proof.

`Build Ocean` tested only the TUI and the daemon. It now also tests `ocean-agent`, `ocean-runtime`, `ocean-protocol` and `ocean-providers`, in one command so their shared dependencies compile once (#2203, #2204, #2212). No test in those four crates is skipped: the two frozen runtime tests that #2203 proposed skipping pass on current main.

Surface's native tests compare its event names, browser keys and room fixtures with the daemon's source, but no job ran them, so a daemon change could break them unseen. `Build Ocean` now runs the `ocean-surface-ui` tests on Linux, and `Build Surface` runs them with the proxy's tests. Renaming one daemon event in a scratch edit made the new step fail as intended. `build-scope.py` is unchanged: a daemon change still does not start the macOS build.

One agent test failed on main. `runtime_wires_the_browser_from_ocean_toml_and_exposes_lifecycle_hooks` built its runtime from the real process environment, which refuses to start without a selected model, so it passed only where one was set. It now uses the same isolated runtime as its neighbours, with every assertion unchanged.

The daemon skip list goes from 16 names to 5. All 16 have merged fixes and pass on macOS; the 11 removed also have a recorded Ubuntu pass. The other five stay until they pass on Linux.

`test-ci-contract.py` was already failing on main, because it still described the build-only rule from #712 while the workflow ran tests. It now pins the exact suites each job runs and the remaining skip list, and the owning docs match.
