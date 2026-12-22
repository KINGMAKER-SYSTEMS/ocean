# One prompt builder with byte limits for Grok, Cursor and Antigravity

- worktree: fix/native-prompt-limits
- date: 2026-12-22
- time: 09:46 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-protocol src/providers/native_prompt.rs, src/providers/native_cli.rs
- validation: `cargo test --locked -p ocean-protocol --lib native_` (54 passed); `cargo test --locked -p ocean-protocol` (0 failed); `cargo clippy --locked -p ocean-protocol --all-targets -- -D warnings`; `cargo fmt --check -p ocean-protocol`; `cargo xtask docs-check`

Grok and Cursor prompts were capped at 40,000 bytes including Ocean's own system text, so large project instructions left room for only the newest message and a keyword extract. Antigravity used a second builder. All three now use `native_prompt::build(provider, context)`, with limits for the whole document of 150,000 bytes for Antigravity and 98,000 for Grok and Cursor. Grok took a 98,310-byte prompt whole and cut one of 100,442 bytes; Cursor borrows Grok's number. Messages are reduced to role, text, tool calls and tool results before they are measured. Over the limit, older large tool results are shortened, then the oldest messages are dropped with their results and a note says how many went. If the system text and the newest message alone do not fit, Antigravity returns its existing error, and Grok and Cursor get them whole with a logged warning. The helper tests from #2476 moved to `native_prompt.rs` with the code.

Merged with session goals (#2560), which had taught the old summary about goals. That summary is gone, so only one rule was left to carry over: when the message that states the current goal is removed, the note about the removed messages ends with the goal block. That takes a message sent into a running turn. A goal that does not fit beside the newest request is left out, and no message is dropped to make room for it.
