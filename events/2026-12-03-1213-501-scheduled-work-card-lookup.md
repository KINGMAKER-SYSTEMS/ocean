# Scheduled room work-card step lookup

- date: 2026-12-03
- time: 12:13
- worktree: factory/501-scheduler-for-scheduled-tick-wak-72b811
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: ocean-daemon room prompts; ocean-surface room work cards

## Change

Address PR #552's valid review finding: embed the existing durable work-card
run ID outside the room transcript and use it to find session steps. Keep
scheduled wakes distinct from mentions and retain legacy mention lookup for
prompts without a run marker. No wire schema or dependency changes.

## Validation

- Ocean OS: `cargo test --locked -p ocean-daemon --bin ocean-daemon room_prompt_distinguishes_scheduled_wakes_from_mentions -- --test-threads=1` — passed (1 test).
- Surface: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui run_turns` — passed (2 tests), covering repeated scheduled anchors, surrounding mentions, missing IDs and empty-room wakes.
- `rustfmt --edition 2021 --check` on the three changed Rust files — passed.
- `git diff --check` — passed.
- Workspace `cargo fmt --all -- --check` reports unrelated existing formatting in daemon `main.rs`; left unchanged. Active CI is build-only, with no formatter/lint gate.
