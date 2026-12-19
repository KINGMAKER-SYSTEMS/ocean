# Filter ocean-tui session discovery to interactive clients (#1663)

- worktree: factory/1663-filter-ocean-tui-discovery-to-in-aa04b6
- date: 2026-12-18
- time: 20:16 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1663-aa04b6, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui sessions::` (26 passed, 0 failed, 2 ignored) and
  `cargo fmt -p ocean-tui -- --check` clean from `platform/ocean-os`;
  `cargo clippy --locked -p ocean-tui --all-targets` reported 0 warnings/errors in changed files
  (failed only on pre-existing `clippy::unused_io_amount` in untouched `crates/ocean-tui/src/shell/daemon_boot.rs:486`).

Added `client_type: Option<String>` to `sessions::Session`, parsed it in
`ocean_session_from_value`, preferred a real trimmed top-level `title` over the first user message
and `{provider}/{model}` fallback, added the `is_interactive_client` allow-list matching
`ocean_agent::system_prompt::surface_flag` plus legacy `None`, and filtered `discover_in` through
it. Updated existing `Session` test literals in `app.rs` and `session_rail.rs`, documented the
filter in `platform/ocean-os/crates/ocean-tui/AGENTS.md`, and added unit tests in `sessions.rs`.
