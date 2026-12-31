time:      [21:45] [12-30-26]
agent:     [qwen4] [codex-qwen4-35b-a3b]
worktree:  factory/2817-roles-a-role-may-name-another-ro-67a02a
type:      [fix]
area:      [platform/ocean-os/crates/ocean-agent]

A `[roles]` value that is exactly the name of another key now resolves through that role, transitively, once at config load (`resolve_role_aliases` in `crates/ocean-agent/src/config.rs`, called from `Reader::config` in `settings.rs`), so `advisor = "slow"` with `slow = "anthropic/claude-opus-4"` runs the advisor on anthropic/claude-opus-4 instead of sending the literal alias `slow` to the provider layer. A cycle (`a = "b"`, `b = "a"`, or `a = "a"`) is detected with a visited set: every role whose chain meets one is dropped from the resolved table — it behaves like an unknown role — and one `warn` names them; the load never hangs and never panics. A value that names no role is unchanged. The rule is documented next to the `[roles]` example in `docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md`. Validation: `cargo test -p ocean-agent --lib config::tests` (new tests `a_role_may_name_another_role_and_resolves_through_it`, `a_role_chain_resolves_transitively`, `a_role_cycle_is_dropped_without_hanging`).
