time: [02:26 EST] [2026-12-03]
agent: [Ocean ocean-glm] [Ocean glm/glm-5.4]
worktree: [codex/issue343-finish-preflight]
type: [bug fix] [workflow]
area: [surface] [testing]

# PR #344 conflict resolution against current main

PR #344 (validate finish credentials before building, issue #343) conflicted
with main in apps/ocean-surface/scripts/surface-scripts.test.mjs after #334
landed. Both sides extended the same contract test: main added an executable
smoke.sh fixture (five synthetic credential configurations, disposable curl,
sleep, ffmpeg and mktemp shims, Bash 3.2 nounset-safe AUTH_ARGS assertion) and
this PR added an executable finish.sh preflight fixture (11 cases, BASH_ENV
functions shadowing curl/trunk, sibling run-surface.sh stub, OCEAN_TEST_BASH).

Resolution keeps both. Imports are the union (readFile, writeFile, mkdtemp,
mkdir, rm, spawnSync, tmpdir). The smoke block runs first, then the finish
block, each in its own try/finally with its own temp directory. The smoke block
comment became a section header matching the file's style; the closing line now
names the actual smoke script and the 11 finish preflight cases. No assertion
from either side was dropped or weakened, and no runtime script changed.

Validation (factory worktree ocean-344-d26273, macOS, Node v26.12.0):
from apps/ocean-surface, node scripts/surface-scripts.test.mjs on /bin/bash
3.2.57 passed twice, and again with OCEAN_TEST_BASH=/opt/homebrew/bin/bash
5.3.20 passed (PASS: actual smoke script ... / ALL PASS: ... 11 finish preflight
cases). node --check and git diff --check passed; no conflict marker remains
anywhere in the tree. Negative controls: the merged test fails on the pre-fix
finish.sh from main (tab user / newline password admitted) and fails when
smoke.sh drops its -u credential argument, so both retained blocks still guard
their contracts. No dependency changed. CI runs no JS formatter or linter;
the full Rust builds and full suite are left to CI. No push, PR edit or merge.

The PR's ledger receipt stays in legacy events.md as staged by the PR head
(attempt 1 correction); existing ledger bytes are unchanged. The dated-event
rule is noted for the release owner rather than re-litigated here.
