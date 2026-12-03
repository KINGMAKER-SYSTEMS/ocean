time: [06:40 EST] [2026-12-03] America/New_York (11:40 UTC)
agent: [codex] [factory run ocean-431-57053c, attempt 1]
worktree: [factory/431-omp-qa01-build-a-reproducible-co-57053c]
type: [feature]
area: [ocean-os] [developer evaluation]

Issue #431. Added `ops/ocean_eval.py` with a pinned pass/fail smoke suite,
detached worktrees in a private fixture repository, and resumable JSON
checkpoints. The runner starts a disposable daemon and uses Ocean's session,
turn, approval, and SSE routes. Candidate selection is limited to the bundled
scripted endpoint and Ocean's fake provider. Test output, patch, and tool
trace are retained per case. An interrupted case can continue from recorded
turn completion, or report an indeterminate score if execution had begun and
its completion is unknown. The next case runs without replaying earlier work.

Validation from `platform/ocean-os`:

- `python3 -B -m unittest discover -s ops -p test_ocean_eval.py` and the same
  command with `python3.13` each passed 11 checks with the daemon smoke skipped.
- Directly compiled the dependency-free `xtask` with `rustc --edition 2021`.
  Its `docs-check` passed for 31 packages, 174 Markdown files, and 204 links.
- `python3 -B -m tabnanny ops/ocean_eval.py ops/test_ocean_eval.py` and
  `git diff --check` passed.
- Independent review verified the daemon request shapes and rechecked fixes
  for SSE deadlines, verifier launch errors, resume input validation, and
  disposable-listener identity checks.
- The opt-in real-daemon smoke stopped at loopback socket bind with
  `Operation not permitted` in the factory sandbox. Live daemon transport
  remains unverified. Paid inference remains outside this offline runner.
