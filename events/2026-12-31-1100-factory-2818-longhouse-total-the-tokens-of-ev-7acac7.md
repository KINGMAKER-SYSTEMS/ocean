time:      [11:00] [12-31-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2818-longhouse-total-the-tokens-of-ev-7acac7
type:      [feat]
area:      [platform/ocean-os/crates/ocean-longhouse]

Longhouse totals the tokens its worker model calls report for each topic. `ModelHandle::ask_counted` returns the provider's input/output usage; `convene` adds each answer's usage to a per-topic `TokenTally` (new `tokens.rs`; a call that reported none adds nothing). The terminal `Converged`/`Aborted` events carry `tokens: {input, output, calls}` and the registry keeps it on the topic snapshot, so `GET /v1/longhouse/topics/{id}` returns it. No ceiling. `LONGHOUSE.md` and `LONGHOUSE_ORCHESTRATION.md` say accounting is built and a ceiling is not. Validation: `cargo test -p ocean-longhouse --lib` (209 tests); `cargo check -p ocean-daemon --tests`.
