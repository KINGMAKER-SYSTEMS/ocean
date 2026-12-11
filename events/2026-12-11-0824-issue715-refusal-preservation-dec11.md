time: [08:24 UTC] [12-11-26]
agent: Codex
worktree: codex/issue715-refusal-preservation-dec11
type: [bug report]
area: [backend]

Issue #715 repairs early refusal mutation on canonical
d7b25fa52c563efac1b04f1d6cd6733f966c4e46 after PR #713.
Resolved-route readiness and pure dispatch controls now precede durable admission.
The same native/strict checks run for every dispatch attempt. Terminal publication
moves from the unconditional wrapper to the post-dispatch response path, preserving
matching-only completion and terminal error/HTTP classification.

Eight native and six strict cases call prompt_with_lease with its matching lease.
Raw JSON fixtures retain completed or unfinished prior records; unfinished cases
repeat both request identity and exact prompt with no accepted-user boundary.
All fourteen detected baseline mutation. The fixed preflight passed; restoring
unconditional wrapper completion made the unfinished cases fail again with zero
dispatches. Invalid-model/readiness preservation, no-tools precedence and terminal
publication after a dispatched primary followed by a refused fallback receive
additional focused coverage. Synthetic routes, injected failures and disposable
storage avoid provider requests, host CLI login and service changes.

The event-bearing head is frozen before final refusal/native/strict checks,
existing terminal and fallback regressions, daemon test compilation, docs-check,
scoped formatting and diff checks. External recovery receipts contain final results.
Independent current-head review, maintainer approval and required builds remain
release gates; no merge, deployment or live acceptance is claimed.

Devlog pass: updated ocean-agent's owning preflight/publication contract.
Parent indexes and ownership are unchanged. No schema, recovery API, startup wiring,
#655/#656 behavior, workflow or existing event file is changed.
