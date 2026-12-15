time: 2026-12-15 06:29 UTC
agent: codex-rt (codex)
worktree: factory/1126-extract-call-demo-outbound-diali-8d746f
type: refactor
area: Ocean OS daemon call HTTP adapters (#1126)

Moved the demo, SIP dialing and signed webhook adapters, request and mapper to
private `calls.rs`. Compared against `e73a7156` to confirm unchanged bodies and
parent code apart from module wiring. Session leases, BusSink, persistence
retries and tests remain in the parent.

Validation: 25 tests passed across separate locked daemon filters `call_demo_`,
`call_place_`, `call_session_`, `router_contract_` (158 current method/path pairs),
`room_finished_on_` and `room_started_on_`. The requested `webhook_action` filter
matched zero, so the last two filters exercised the mapper. Both voice feature
checks, daemon formatting, docs-check and diff checks passed. Denied-warning
Clippy stopped at four existing ocean-providers lints. Daemon-only Clippy also
reported unrelated diagnostics. Full daemon tests and workspace test compilation
remain CI gates. No live provider calls.
