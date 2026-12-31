---
time:      [21:10] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2837-longhouse-topic-tokens-drop-the-c892c1
type:      [fix]
area:      [platform/ocean-os/crates/ocean-longhouse] topic tokens for empty answers
---

`ModelHandle::ask_counted` no longer drops the usage of a call that answered without text: it returns `Asked` with empty `text` and the reported usage, and `ModelHandle::ask` and convene's `ask_counted` still treat it as no answer (`None`). A call with no reported usage still returns `None` and adds nothing.

Validation: `cargo test -p ocean-longhouse --lib convene::` (57 passed, incl. `empty_answer_with_reported_usage_is_counted_but_is_no_answer`), `cargo fmt -p ocean-longhouse`.
