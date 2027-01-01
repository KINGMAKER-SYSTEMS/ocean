---
time:      [02:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2888-try-the-roles-tiny-model-first-w-d403dd
type:      [feature]
area:      [platform/ocean-os/crates/ocean-agent] chat titles try the `[roles] tiny` model first
---

`Runtime::state_for_title` now puts the model of `[roles] tiny` (already resolved of role references and a `:level` suffix) before the cheapest priced models and the chat's own model. It passes the same `usable` checks as before (chat's provider, stays local, not a native CLI, not Fake, ready); when it fails one or does not resolve, the order is as it was. Without `tiny` nothing changes. The lookup is in `session/autotitle/tiny.rs`. `docs/OPERATIONS.md` "Chat titles" still needs a word about `tiny` (open PR #2806).

Validation: `cargo test --locked -p ocean-agent --lib title`; `cargo test --locked -p ocean-agent --lib chat_titles` (run with TMPDIR outside `factory/worktrees`, because chats there are not counted as a person's).
