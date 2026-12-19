time: [03:39AM America/New_York] [12-19-26]
agent: [ocean-glm (Ocean glm/glm-5.4, factory run ocean-712-4065a7)]
worktree: [factory/712-restore-automatic-ci-to-the-auth-4065a7]
type: [regression repair]
area: [ci]

Issue #712 restores automatic CI to the authorized build-only scope after
merged PR #682 (e61e78179) added broad automatic ocean-tui and ocean-daemon
test steps with a skip list and raised Build Ocean's timeout from 40 to 60
minutes, contradicting the standing build-only instruction and the root
contract. `.github/workflows/ci.yml` is restored byte-identical to its
pre-#682 base (verified with a python cmp against a detached worktree of
e61e78179~1): scope selection plus the two named build jobs `Build Ocean`
and `Build Surface`, one locked build step each direction, 5/40/60-minute
timeouts, read-only permissions, same-ref cancellation, Surface artifact
builds; no automatic test steps or skip list remain. Substantive test fixes,
targeted local verification and manual release probes stay untouched, and
release/auto-release workflows are unchanged.

john's console decision added a standing guard:
`.github/test-ci-contract.py` (10 tests, stdlib only). Its
`AUTOMATIC_TRIGGERS` table is the single authorization source for automatic
triggers (ci.yml: pull_request+push; release.yml: push; auto-release.yml:
schedule; anything else must be workflow_dispatch-only) and hard-fails if an
automatic workflow gains non-build jobs or unauthorized triggers. It also
checks the restored job set, conditional-on-scope selection, single locked
build step with no test steps or skip list, Surface artifact builds,
timeouts, permissions and cancellation. First run against the regressed
head failed exactly as intended (broad cargo test steps, 60-minute Build
Ocean timeout, unaligned .github devlog); after the restore it passes.
`.github/AGENTS.md` Local Contracts now codify the build-only automatic CI
contract and Verification lists the guard command; `test-build-scope.py` (7
tests) and `test-release-workflow.py` still pass; `actionlint` passes over
the repository. Hosted `Build Ocean`/`Build Surface` runs, the independent
exact-head review and merge remain held for the maintainer gate; no
protections, billing, paid resources, release workflows or live services
changed.
