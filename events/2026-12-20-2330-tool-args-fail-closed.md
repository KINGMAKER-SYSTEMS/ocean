# Malformed tool-call arguments fail closed on OpenAI-compatible routes

- worktree: fix/refuse-broken-tool-calls
- date: 2026-12-20
- time: 23:30 EST
- agent: claude (Opus 5.5)
- type: fix
- area: ocean-protocol tool_args + providers/openai.rs; ocean-runtime agent_loop Phase 1 gate
- validation: `cargo test --locked -p ocean-protocol --lib`; `cargo test --locked -p ocean-runtime`; `cargo clippy --locked -p ocean-protocol -p ocean-runtime --all-targets -- -D warnings`; `cargo fmt --check` on both crates.

Argument text that is not a JSON object used to become `{}`, so a tool could run with no arguments or fail with an unrelated error. It now becomes a marker the agent loop answers with a short error result ("tool not run: …") before the permission gate. Only a trailing comma after a value is repaired; truncated, single-quoted, double-encoded or otherwise ambiguous text is refused. Feedback carries only the error kind, position and length, never argument contents. Valid and repaired calls take the unchanged permission path. `agent_loop_e2e::abrupt_eof_without_terminal_event_is_an_error` already fails on base `0a179b6` and is unrelated.
