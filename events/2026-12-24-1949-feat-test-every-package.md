# Test every package on each pull request

- worktree: feat/test-every-package
- date: 2026-12-24
- time: 19:49 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: gh-actions
- area: .github, ocean-os ops (auto release, browser pool), ocean-daemon tests
- validation: real runs of `ci.yml` from this branch: all ten jobs green (run 51649748202); with a broken ocean-store test, a Clippy error, a type error under `cfg(target_os = "macos")` and a broken script test, exactly `Packages`, `Lint`, `Daemon on macOS` and `Rules` red, and with them `Build Ocean` and `Build Surface` (run 51652975589); `python3 .github/run-script-tests.py rules installers`; `actionlint .github/workflows/ci.yml`; `cargo fmt --all --check` in all three workspaces

Two build jobs tested 7 of 32 packages, one after the other. Seven jobs now run side by side and cover all of them, plus rustfmt, docs-check, Clippy, `cargo deny`, the desktop app's tests, the Swift tests, and the script tests. The owner's plan of 2026-12-22 replaces the rule against separate test, lint and audit jobs.

- `Build Ocean` and `Build Surface` keep their names and only judge the other jobs. They always run, and are green only when each job succeeded or `scope` said the change cannot affect it.
- A pull request is measured by its base's copy of `build-scope.py`, so it cannot excuse itself. On main the comparison starts at the last green commit, no push cancels the run before it, and a skipped build is no longer releasable.
- What Ocean and Surface compile from each other's folder is read from the code, so a change to ocean-providers now builds the desktop app.
- `.github/run-script-tests.py` lists every script test. A new one that is not listed fails `Rules`.
- Only main saves build caches.
- Found on the way: on Linux the browser pool's isolation canary went on listening after the pool had closed it; three debug adapter tests failed on a fresh Mac, where `/usr/bin/python3` takes seconds to find the interpreter. Four tests that allowed 100 to 500 ms for a turn of the scheduler no longer do. The evaluator gave up on a daemon that listened but needed over two seconds to answer; now the case's own deadline limits that wait. A test of computer control expected the same number of reads from every run; a slower one has fewer.

Still open: Clippy's warnings (19 places) and `cargo deny`'s advisories do not fail `Lint` yet.
