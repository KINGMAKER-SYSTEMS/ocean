time: [03:31 EST] [12-02-26] (2026-12-02 08:31 UTC)
agent: [Codex] [GPT-6] [PR226 recovery builder]
worktree: [codex/pr226-recovery]
type: [refactor] [handoff]: Reconcile PR226 with merged MCP HTTP bounds
area: [backend] [testing]

Live PR226 was verified OPEN at frozen head
414b1079edc8168ce3e1bb2ad2d03347991e18b7 on
swarm200/issues/mcp-http-body-bound before mutation. Created this isolated recovery
branch from that head; merged pinned fresh canonical main
a7e751a92e2e620d5770efa7a01be0e6f352beba after external PR382
(e5670e75c42e5eb724c65849682a041d61084632) introduced overlapping body bounds.
Only transport.rs conflicted. Original user/local trees and other owners remain
untouched.

Supersession assessment: PR382 already provides the 16 MiB JSON/error/SSE cap
and stronger complete-reply SSE queueing. Those implementations and tests are
retained; the prior PR226 incremental SSE queueing is superseded. Useful remaining
PR226 behavior is strict UTF-8 body decoding and HTTP status preservation when
error body size, decoding or transport reads fail. Main plus the retained error
fixture failed: oversized 502 returned only the size error without its status.

The resolved transport keeps main's size checker and SSE parser/queue path.
Content-Length is still rejected before success/session/202 handling; its error
context now preserves failed HTTP status. Body read/decode errors also preserve
status. Retained held-open fixtures prove chunked/EOF-delimited JSON and
unfinished SSE-event overflow fail without EOF; exact-limit chunked JSON still
succeeds. Main's atomic SSE, comments, multiline, size-boundary and error fixtures
remain. Added 202 to main's oversized-length status cases.

Validation on Mac mini, jobs1, released PR342 cache, absolute synthetic absent
auth/config paths, unchanged HOME:
- Baseline error-status fixture against main production: failed as expected.
- cargo test --locked -p ocean-mcp: 33 library +10 bridge unit +9 MCP integration
  +2 server integration tests passed, 54 total; zero doctests.
- rustfmt --edition 2021 --check on transport.rs: passed.
- git diff a7e751a9 --check: passed for the net candidate diff.
Logs: /tmp/ocean226-recovery/baseline.log and final.log.
No broad lint/audit/workspace matrix or live endpoint acceptance is claimed.

Devlog pass consolidated cap/status/strict-decoding/atomic-queue contracts in
the nearest MCP guide. Parent ownership and child indexes did not change.
All existing dated events and legacy events.md are preserved; main's newer
history remains, and the existing PR226 event is retained. Explicit user
immutable-event and approval instructions override stale ledger clauses.

Issue239's long unfinished-line parser deadline and root PR240's send-error
propagation repair remain separate; neither is claimed fixed here. Independent
exact-head review, detached verification, real required builds and existing
maintainer approval holds still apply. Builder returns exclusive release custody
to root after this local event-bearing commit; no push, PR mutation, canonical
merge or deployment was performed.
