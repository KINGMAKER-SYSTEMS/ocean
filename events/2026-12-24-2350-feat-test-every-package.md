# Close the gaps a review found in the selection of jobs

- worktree: feat/test-every-package
- date: 2026-12-24
- time: 23:50 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: fix
- area: .github (build scope), ocean-surface-proxy and ocean-daemon tests, ocean-subagents, daemon updater
- validation: `python3 .github/test-build-scope.py`; `test_update_ocean_daemon.py` (55 passed); on Linux `cargo xtask docs-check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, the tests of ocean-agent, ocean-surface-ui and ocean-surface-proxy and the changed ones of ocean-daemon

- The proxy test of the sign-in log failed about once in 100 runs, and it now stands behind both required checks. `tracing` remembers for the whole process whether anybody wants a log statement. With one subscriber it asks only the thread that reaches the statement first, so a parallel test could switch the statement off for the test that listens. With another thread first the test always failed; with a second subscriber it passes, also in 500 repeated runs. Four log tests in ocean-daemon and ocean-agent had the same fault and get the same repair.
- A document that a test reads counts as code. A change to the operator guide's route list used to pass without the test that compares it with the routes.
- `build-scope.py` also follows a path that a test joins to its package's folder, and the workspace manifest behind `workspace = true`. The one test in the daemon that read the web client's source now stands in the web client.
- The daemon updater no longer accepts a skipped `Build Ocean` or `Build Surface`; both always run now.
- ocean-agent's tests compile alone again. They use tokio's paused clock, which only other packages switched on.
- ocean-subagents: a poll that asked the daemon just before the time limit cancelled the turn could write `running` over `cancelling`, and the run then looked alive until the next poll. A late answer no longer takes a turn back. This turned one full run of the branch red; the new test makes the poll late on purpose and failed before.
