# ocean-tui shell/sessions.rs helper unit tests (#1316)

- worktree: factory/1316-ocean-tui-shell-sessions-rs-unit-0284ae
- date: 2026-12-16
- time: 22:51 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1316-0284ae)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/sessions.rs

Added direct unit tests for the private pure helpers ocean_title (missing or
non-array "messages" yields None; assistant turns and empty/injected-context
user turns are skipped so the first real user message wins; string content and
block-array content both work), message_text (no content yields ""; string
content is cleaned like clean_history_text including tag stripping and notice
discarding; array content joins only text blocks, skipping tool_use/image) and
strip_client_tag (known tags match case-insensitively including "[?]", unknown
tags or missing brackets yield None, leading whitespace after the tag is
trimmed). No production code changed.

Validation: `cargo test -p ocean-tui shell::sessions` — 22 passed, 0 failed;
rustfmt --check clean on the changed file.
