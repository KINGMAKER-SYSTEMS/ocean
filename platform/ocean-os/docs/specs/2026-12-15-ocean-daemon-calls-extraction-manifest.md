# Call HTTP extraction (#1126)

Move these definitions from `crates/ocean-daemon/src/main.rs` to private sibling
`src/calls.rs`. Keep their bodies and parent characterization tests intact.

| Symbol | Parent access and dependencies | Invariant |
| --- | --- | --- |
| `call_demo` | Router, Axum state/JSON, UUID, ocean-call orchestrator, `BusSink`, Ocean events | Keep the unique room, five final segments, summary timing, transcript persistence and end ordering. |
| `PlaceCallRequest` | Axum JSON and parent test constructors | Deserialize the same required `to: String`. |
| `call_place` | Router, SIP config and bridge, session helpers, event bus | Normalize before credentials (400), retain both 503 envelopes, reserve before dialing, hand off on 200 and emit the end event on 502. |
| `webhook_action_to_event` | Webhook and parent tests, ocean-call actions and ocean-core events | Preserve room IDs, empty participants, zero duration and ignored actions. |
| `call_webhook` | Router, headers, raw string body, LiveKit environment, verifier and session helpers | Missing configuration stays 503. Verify before dispatch. Keep 200 for rejected signatures, ignored actions, deduplicated joins and end emission before finish. |

Use `pub(super)` for the five definitions and the request field. Import the
mapper and request in the parent only for tests. Leave all routes, middleware,
`AppState`, `BusSink`, and persistence retries in the parent. The separate
[#1128 extraction](2026-12-15-ocean-daemon-call-session-extraction-manifest.md)
places `spawn_call_session` and audio pipelines in `calls.rs`. Use the session
leases and begin/finish helpers already in `calls.rs` and preserve its LiveKit room-token policy. No provider calls or new seams.

Run separate locked daemon filters `call_demo_`, `call_place_`, `webhook_action`,
`call_session_` and `router_contract_` (158 current method/path pairs, up from the original 72).
Also run `room_finished_on_` and `room_started_on_` for the parent mapper tests,
whose names omit `webhook_action`. Check both voice features,
formatting and docs. CI covers daemon tests and workspace test compilation.
Independent reviewer pending assignment by the Ocean maintainers. Compare the
five definitions and router against rollback commit
`e73a715663ea5599978238e36f8509c1fdabe89d`. To roll back, revert this extraction
and restore the contiguous parent definitions from that commit.
