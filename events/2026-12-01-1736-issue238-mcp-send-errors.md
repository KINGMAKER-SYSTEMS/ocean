time: [12:36] [01-12-26] America/New_York (17:36 UTC)
agent: [Codex desktop] [factory release coordinator]
worktree: [codex/issue238-mcp-send-errors]
type: [bug report] [handoff]
area: [backend] [testing] [analysis]

Implemented the related MCP follow-up tracked in issue #238 after the existing owned PRs #226, #227 and #228 reached frozen, source-reviewed, passing-build heads awaiting maintainer approval. Their heads remain unchanged; PR #230 remains with its existing author.

Transport send/read failure now terminates the MCP client connection, closes outbound admission, discards queued messages without replay, and completes all pending request slots with a bounded diagnostic from the original error chain. JSON-RPC response errors remain request-local. Pending callers complete before best-effort transport cleanup, which is limited to one second. Diagnostics are limited to 4 KiB without splitting UTF-8. The nearest MCP devlog records the terminal-failure contract; parent indexes and ownership are unchanged.

Executed regression evidence: a tests-only snapshot of canonical main af8eb605e882814360df82549c28326e247184e4 failed client::tests::http_send_failure_reaches_caller_without_request_timeout at its 3-second outer deadline, rather than reporting the HTTP failure before the 60-second request timeout. With the fix, cargo test --locked -p ocean-mcp passed all 49 tests (28 library, 10 binary, 9 client integration, 2 server integration). New coverage includes real loopback HTTP error/read failure, healthy and request-local RPC error behavior, concurrent/cancelled pending slots, no replay, bounded cleanup and UTF-8-safe error diagnostics. Formatting and git diff --check passed. No provider credentials or live daemon actions were used.

The Mini had no idle CPU at the capacity check (load about 33 on 10 CPUs, later higher), so no build was added there. Verification moved to the desktop after confirming about 52% CPU idle, 56% available memory and 8 GB free storage; one build job, disabled debug/incremental output, lower process priority, cleared proxy environment and absolute synthetic auth paths bounded the fixture run. Storage remained above 7 GB. This is host-capacity fallback evidence, not continuous-service or client-disconnection recovery proof.

Separate read-only analysis of issue #239 found repeated-prefix parsing in locked eventsource-stream 0.2.3 as a likely explanation for the earlier unfinished-SSE-line fixture deadlines. The source behavior predates #226; no new timing reproduction or parser fix was performed. Findings and limitations are recorded in issue239 comment7319443144. This change does not fix #239 or modify the frozen HTTP cap PR.

Independent final-head review and required hosted builds follow this receipt. Maintainer approval remains held under #54/#90. No merge, deployment or live product acceptance is claimed. Existing dated events and legacy events.md remain unchanged.
