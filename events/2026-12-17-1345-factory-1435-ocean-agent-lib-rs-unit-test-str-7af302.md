# Unit-test strip_data_url_prefix in ocean-agent lib.rs (#1435)

- worktree: factory/1435-ocean-agent-lib-rs-unit-test-str-7af302
- date: 2026-12-17
- time: 13:45 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent
- validation: `cargo test --locked -p ocean-agent --lib strip_data_url_prefix`

Added four tests to lib.rs's test module pinning `strip_data_url_prefix`:
base64 data URL (and empty body) stripped, plain base64 unchanged, non-base64
data URL unchanged, non-"data:" string containing "base64," unchanged. No
production lines changed.
