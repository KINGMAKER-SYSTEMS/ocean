time: [11:43] [01-12-26] America/New_York (16:43 UTC)
agent: [Codex desktop] [factory release coordinator]
worktree: [codex/factory-pr226-dec1]
type: [bug report] [handoff]
area: [backend] [testing] [review]

Reconciled PR #226 onto canonical main af8eb605e882814360df82549c28326e247184e4, retaining the original PR head f6ecd769e31ffcfa3863ef8c7018d87a3c2a7c00 and main as parents. Canonical legacy events.md and all existing dated event files are unchanged. The heartbeat's explicit immutable-history contract governs this reconciliation; the PR-only legacy addition is preserved verbatim below.

Kept the 16 MiB HTTP body and cumulative POST SSE limit, repaired loss of HTTP status when reading an error body fails, and added bounded loopback fixtures for chunked and close-delimited overflow without EOF, exact-limit JSON acceptance, cumulative SSE overflow before an event terminator, and HTTP status retention on oversized, invalid UTF-8 and truncated error bodies. The owning MCP devlog records this stable transport contract; parent indexes and ownership are unchanged.

Validation: cargo test --locked -p ocean-mcp passed all 50 tests (29 library, 10 binary, 9 client integration, 2 server integration) on the Mac mini. The focused transport suite passed all 12 tests. Cargo formatting and git diff --check passed. No automatic CI matrix or dependency changes were introduced. Independent final-head review and hosted Build Ocean remain release gates; Build Surface is selected by the existing workflow. Required independent maintainer approval remains held under issues #54/#90. No merge, deployment or live product acceptance is claimed.

A single unfinished SSE data line exceeded both 5-second and 30-second fixture deadlines. It is not counted as passing or fixed: issue #239 records the observation and unknown cause. The passing cumulative SSE fixture uses complete short data lines without an event-terminating blank line. Issue #238 separately records the pre-existing MCP client path that logs transport send failure then waits for response timeout; this PR does not fix it. Both issues were created and read back. The repair worker stopped after a platform safety filter during fixture diagnosis; the coordinator preserved the patch and completed the scoped local-fixture validation.

Original PR-only legacy receipt, preserved verbatim as historical text:
```text

_________________________________________________________________________________
time: [15:32] [22-11-26]
agent: [Ocean finish-ocean-prs]
worktree: [swarm200/issues/mcp-http-body-bound]
type: [bug fix]
area: [docs]

Completed PR #226 devlog receipt. MCP HTTP replies are capped at 16 MiB, including error bodies and cumulative POST SSE bytes. Content-Length is an early rejection only; streamed bytes are counted before buffering.
validation: Reviewed PR diff against main and existing successful applicable CI; git diff --check passed. Documentation-only follow-up; no runtime code changed.

```
