time: [22:03 EST] [2026-12-01]
agent: [Codex desktop] [root release owner]
worktree: [codex/issue332-smoke-bash]
type: [refactor] [workflow]
area: [testing] [review]

# Reconcile PR334 with merged Surface toolchain checks

External PR335 merged as 2da0d02a0a38742bf607e478c03c5f53748e62ca,
creating an actual conflict in scripts/surface-scripts.test.mjs. Merged that
canonical main into the owned PR334 branch, retaining both all seven entry-point
PATH checks and the five executable smoke credential fixtures. The final success
message follows both sets of checks. No upstream runtime/build-script behavior
was independently changed by this reconciliation.

Validation: the combined test file passes on macOS Bash3.2 with synthetic command
shims and no network/provider traffic; bash syntax and staged diff checks pass.
The committed detached tree is checked before push. Previous source ACK and hosted
Surface PASS46796620336 applied to 20642fba only; this new head requires fresh
independent review and required hosted checks. Maintainer approval is still held.

Devlog pass: merged owning guides already describe both test contracts; root and
child indexes need no further change. Existing event files and legacy events.md
were untouched. This new entry precedes final head review and checks.

External PR324 merged as43a8e5dd6c1b83a4fa08138a5090d4dfdb72baa5 with
SurfacePASS46797056842. This is a merge observation, not an approval or deployment
claim. Current daemon/proxy revisions remain separate; no live acceptance or24/7
availability is claimed. Other owners and the six other root frozen heads remain
unchanged. Root retains exclusive release ownership of PR334.
