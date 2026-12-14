# Issue #1036 — honour `max_turns` and report true model rounds

- worktree: `factory/1036-honour-max-turns-on-agent-turn-r-99205c`
- date: 2026-12-14
- time: 05:00 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
- type: code
- area: `platform/ocean-os/crates/{ocean-agent-sdk,ocean-core,ocean-runtime,ocean-agent,ocean-daemon}`

Added optional `AgentTurnRequest.max_turns` and passed it through daemon admission to the agent loop. Positive request caps take precedence over the environment/default budget; Stop-hook continuations share the remaining budget. Completion events expose `stop_reason` and `model_rounds`. Sessions persist cumulative and last-turn model-round counts independently of transcript trimming; prompt timeout and Room cancellation results preserve checkpointed round counts. Client constructors and protocol fixtures accept the additive fields.

Validation (from `platform/ocean-os`, with isolated scratch Cargo directories and `RUSTC_WRAPPER=`):
- `cargo test --locked -j 4 -p ocean-daemon --test agent_turn_max_turns`: 2 passed. Against an isolated daemon/local provider, `max_turns: 3` uses 3 rounds normally or 4 when a synthesis tool call is refused, reports `max_turns` and the exact count through SSE and session GET. Also covers early completion, 105 rounds with trimmed history, and synchronous timeout accounting.
- `cargo test --locked -j 4 -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply`: 1 passed.
- `cargo test --locked -j 4 -p ocean-agent --lib stop_hook`: 3 passed.
- `cargo test --locked -j 4 -p ocean-agent --lib failed_turn_reports_usage_for_the_rounds_that_completed`: 1 passed.
- `cargo test --locked -j 4 -p ocean-agent-sdk --lib turn`: 10 passed.
- `cargo test --locked -j 4 -p ocean-core --lib prompt_response_reports_terminal_fields_and_accepts_older_daemons`: 1 passed.
- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon cancelled_room_turn_preserves_checkpointed_model_rounds`: 1 passed after correcting the inherited fixture's superseded request marker.
- `cargo check --locked -j 4 --workspace --tests`; `cargo clippy --locked -j 4 -p ocean-agent-sdk --all-targets -- -D warnings`; modified Rust files checked with `rustfmt --edition 2021 --config skip_children=true --check`; `git diff --check HEAD`.
