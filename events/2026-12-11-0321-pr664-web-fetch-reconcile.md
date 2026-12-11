time: [03:21 UTC] [2026-12-11]
agent: Codex worker, web_fetch_backlog_dec11
worktree: codex/pr664-recovery-dec11
type: [refactor] [bug report]
area: [backend] [testing] [review]

Reconciled PR #664 (issue #514) head e0ed8a0ba54d734ea2f6d61ddc1bef09206a2c20
with canonical main 0653aa54c76e55b0827912d87bbce40b7293818c in a new isolated
Mac mini worktree. The previous owner released its run after the automatic
400-line limit; existing owner checkouts and the primary dirty events.md were
preserved. Root retains release custody after worker handoff.

The shared bounded transport retains main's complete/over-cap/interrupted capture
classification, exact-fit handling, bounded rendered excerpt metadata and partial
body behavior. Public-document requests validate initial/redirect URLs, disable
proxies and pass only a wholly public DNS answer from the connector's resolver.
Fixed the candidate's ten-hop public limit to match issue #514's five-redirect
decision; the registered legacy web_fetch tool retains ten-hop redirects,
loopback and proxy behavior. Requested/final transport URLs remain available;
visible citations must use SourceCitation. No extraction caller or other daemon
fetch policy was changed.

Validation: cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests
passed all 15 tests using jobs=1, synthetic absolute auth/config/XDG paths and
preserved HOME. Fixtures use loopback sockets and deterministic resolver answers,
not public network calls. The new five/six-hop regression failed under a temporary
restoration of the old public ten-hop limit (2-second fixture deadline), then the
correct limit was restored and all 15 tests passed again. Existing hashline
dead-code warnings remain. Scoped rustfmt and net diff checks passed.

Recovery context reported by the coordinator: all 23 previously checkpointed PRs
are merged; superseded PR #623 was closed after independent source comparison
against merged #626/#627. This does not claim acceptance or deployment of the
current recovery. Desktop storage recovered to about 30 GB free; Mini had about
79.6 GB free before this jobs=1 build. Capacity and scheduler observations do not
prove continuous unattended operation.

Required hosted builds, exact-head independent review, current-head approval
under issue #54, merge, deployment and live acceptance remain separate gates.
No push, merge, deployment, provider invocation or service restart was performed
by this worker. The nearest runtime guide was updated; parent ownership/indexes
are unchanged because no boundary or package structure changed. Prior event
entries and legacy history remain untouched.
