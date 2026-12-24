# Close a permission question once Ocean settled it

- worktree: feat/person-approvals
- date: 2026-12-24
- time: 17:40 UTC
- agent: claude (Claude Opus 5.6)
- type: issues
- area: approvals in `ocean-rs` and the editor bridge
- validation: `cargo clippy --locked -p ocean-cli -p ocean-acp --all-targets`; `cargo test --locked -p ocean-cli -p ocean-acp`; the permission mode tests of `ocean-tui`; `cargo xtask docs-check`.

A call that needs a person is denied after ten minutes, but `ocean-rs` and `ocean-acp` read no events while they waited for an answer, so the old question stayed on screen and hid the next one. Both now keep reading. `ocean-rs` says that the call no longer waits and shows the next question; the line reader is shared, and what was typed for the old question does not answer the new one. The editor bridge gives every question its own task, marks the tool call of a settled question as failed with the reason, and drops a late answer. The new test drives the real `ocean-acp` over stdio and showed that the catch-all message handler also took the editor's answers and turned each of them into an error, so an Allow in the editor reached the daemon as a deny; answers now go on to the question that waits for them. `ocean-rs prompt --yolo` does what its help says, the same as `--permission-mode allow`. The terminal design notes, the operator guide, the SDK README and the approval menu no longer say that nothing pauses or that the card shows no fields.
