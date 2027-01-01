---
time:      [22:00] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2838-ocean-acp-gives-up-on-a-prompt-w-887203
type:      [fix]
area:      [platform/ocean-os/crates/ocean-acp] resend a prompt lost to a transport error
---

`run_turn` sends the prompt once more, with the same `message_id` and decision token, when `POST /v1/agent/turns` fails with a transport error (`DaemonClient::is_transport_error`: reset, timeout, no answer) before `TurnStarted` arrived. A refusal from the daemon is still reported at once. The answer to the resend binds to the first turn: a finished one ends the prompt with its status, a running one is bound as the turn.

Validation: `cargo test -p ocean-acp` (new `tests/turn_resend.rs`: lost POST is sent again under the same id and the prompt completes; 400 refusal gets one POST), `cargo clippy -p ocean-acp --tests`, `cargo fmt -p ocean-acp`.
