time: [07:59 UTC] [12-11-26]
agent: Codex
worktree: codex/pr676-policy-reconcile-dec11
type: [workflow]
area: [testing]

Reconciled PR #676's frozen retention-verification head
89e8432bcb8632f9139f65cc9ab008a666b54965 with canonical main
6c897d199e29dfbf510ddc285c57fa7c2bee6cc6 after PR #717's transport-policy refactor.
The only conflict was the crates index paragraph: it now routes both explicit
transport policies and exact-body artifact recovery to the owning runtime guide.

Production web_fetch code and capability wiring remain byte-identical to main.
Existing retention and registered-read acceptance fixtures are preserved, alongside
main's URL/DNS/redirect policy coverage. No additional runtime behavior or coverage
is introduced. Both parent histories and every prior event are retained unchanged.

The event-bearing head is frozen before focused web_fetch units, registered
web_fetch artifact wiring checks, docs-check, scoped formatting and diff checks.
Final results are recorded outside the source tree in the factory recovery receipts.
Independent exact-head review, current-head maintainer approval and required builds
remain release gates. No push, merge, deployment or live acceptance is claimed.

Devlog pass: merged the existing owning index contracts and retained the auto-merged
runtime guide. Root and child indexes need no structural changes.
