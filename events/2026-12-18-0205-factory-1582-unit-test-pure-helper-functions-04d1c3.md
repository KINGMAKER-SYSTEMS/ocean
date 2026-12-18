# Unit-test pure helper functions in ocean-agent (#1582)

- worktree: factory/1582-unit-test-pure-helper-functions-04d1c3
- date: 2026-12-18
- time: 02:05 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) (factory run ocean-1582-04d1c3, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-agent
- validation: `rustfmt --check --edition 2021` on all seven modified files (passed); `cargo test --locked -p ocean-agent --lib <mod>::tests` across all seven modified modules (133/133 passed, including all 10 new unit tests); `cargo test -p ocean-agent --lib` (465 passed; 3 unrelated pre-existing failures in `lib.rs`).

Added focused unit tests (no production code edits) for pure helper functions in `ocean-agent`:

- `src/advisor_activity.rs`: `text_of` (empty content, mixed text/image/non-text blocks).
- `src/agentdir.rs`: `snapshot_stems` (directory filtering, extension filtering, nested paths) and `builtin_tool_names`.
- `src/memory_tools.rs`: `memory_error` (all `MemoryError` variants).
- `src/oauth_refresh.rs`: `block_and_backups` (primary only, primary with numbered/named backups and blank-label filtering, missing primary, non-object root).
- `src/room_mail.rs`: `thread_json`, `message_json`, and `page_json` (fields, optional nulls, truncation limits, pagination and overflow metadata).
- `src/room_resources.rs`: `catalog_text` (empty vs populated entries).
- `src/system_prompt.rs`: `web_surface_prompt`, `tui_surface_prompt`, `cli_surface_prompt`, and `voice_surface_prompt`.
