date: 2026-12-20
time: 13:47 UTC
worktree: factory/2170-group-surface-session-drawer-int-8813d2
agent: codex-rt (codex)
type: feature
area: Ocean Surface session drawer

# Group non-chat sessions after chat projects (#2170)

Preserve paging and every session. Group non-chats by daemon kind and subgroup,
show the hidden count, and expand a non-chat section by default only for its
active session. Older daemons use only factory/worktrees cwd components.

Validation in apps/ocean-surface
- cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui passed (1251 tests including a 125-session fixture).
- cargo check --locked -p ocean-surface-ui --target wasm32-unknown-unknown passed.
- rustfmt checks passed for the changed Rust files.
