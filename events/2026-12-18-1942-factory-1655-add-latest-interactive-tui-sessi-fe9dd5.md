# Latest interactive TUI session resolver in ocean-tui (#1655)

- worktree: factory/1655-add-latest-interactive-tui-sessi-fe9dd5
- date: 2026-12-18
- time: 19:42 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast) on rt-server-1 (factory run ocean-1655-fe9dd5, attempt 2)
- type: feature
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui shell::sessions::tests` (27 passed, 0 failed, 1 ignored) from platform/ocean-os; `cargo fmt -p ocean-tui -- crates/ocean-tui/src/shell/sessions.rs`; `cargo clippy --locked -p ocean-tui --bin ocean-tui -- -D warnings` clean for this change.

Added `latest_interactive` and `latest_interactive_in` beside `resolve` /
`resolve_in`. Only records whose `client_type` is exactly `tui` qualify.
The newest match whose `workspace_root` (else `cwd`) falls under the project
root wins, including worktrees beneath that root; otherwise the newest TUI
session in the store is returned. Rank is `updated_ms`, the file mtime in
milliseconds when that field is absent, then session id, then path. Both
functions stay `#[allow(dead_code)]` until the follow-up `--continue` task
wires the CLI. Fixture tests cover root preference, store-wide fallback,
rejected client types, an empty result, and the rank order, without mutating
`HOME`, `XDG_CONFIG_HOME`, `OCEAN_CONFIG_DIR`, or `USERPROFILE`.
