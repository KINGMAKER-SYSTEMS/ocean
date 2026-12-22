# Auto-compact long native CLI sessions before sending

- worktree: factory/2377-foreman-chat-auto-compact-long-s-590b6b
- date: 2026-12-22
- time: 14:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: ocean-os ocean-protocol native CLI prompt (#2377)
- validation: `cargo test --locked -p ocean-protocol --lib native_`; `cargo clippy --locked -p ocean-protocol --lib`; rustfmt.

Native CLI hosts (antigravity, grok, cursor) got the whole conversation as one JSON document and cut it at their input limit, so the newest request was lost in long Foreman sessions. `providers/native_prompt.rs` now builds the document: over 40 KB it keeps the latest user message and everything after it whole, keeps recent turns while they fit, drops older messages whole, and adds a `compaction` field with a bounded summary (config changes with backup paths, decisions, open tasks, pending items, earlier requests). No `<truncated` marker is produced.
