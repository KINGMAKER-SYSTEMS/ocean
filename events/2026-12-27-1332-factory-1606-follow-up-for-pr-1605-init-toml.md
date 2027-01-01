time:      [13:32] [12-27-26]
agent:     [qwen4-codex] [codex qwen4-uncensored]
worktree:  factory/1606-follow-up-for-pr-1605-init-toml-925010
type:      [docs]
area:      [ocean-heartbeat]

PR #1605 added the optional `agent` and `max_turns` keys to the heartbeat TOML config, but the docs page and the `init` sample never mentioned them. The ocean-heartbeat docs page now has a Routine config section listing every key, including both new ones, plus an `init` example. The `init` command appends comment lines for `agent` and `max_turns` to the starter TOML it writes, so the sample config itself names them while both keys stay unset. A unit test checks the generated file mentions both keys and still parses with `agent` and `max_turns` absent. Verified with `cargo test -p ocean-heartbeat`.
