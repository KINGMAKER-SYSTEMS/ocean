# ocean-agent: validate [browser] seed_profile and expose browser lifecycle hooks on AgentRuntime

- worktree: factory/1997-add-browser-config-to-ocean-toml-1788aa
- date: 2026-12-22
- time: 00:14 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: feat
- area: platform/ocean-os/crates/ocean-agent/src/config.rs, src/lib.rs
- validation: `cargo test -p ocean-agent --lib config::` (23 passed); `cargo test -p ocean-agent --features legacy-chromium --lib browser` (8 passed); `cargo test -p ocean-agent --lib runtime_wires_the_browser` (default build, passed); `cargo clippy -p ocean-agent --features legacy-chromium -- -D warnings` (clean).

The `[browser]` section and its BrowserProvider wiring already landed in #2280. This adds what was missing: `seed_profile` is rejected when it points at an everyday Chrome profile (macOS, Linux, Windows locations) and, for the local backend, when it is not an existing directory. `AgentRuntime` gains `close_browser_session`, `reap_idle_browsers`, `browser_session_profile_dir`, `active_browser_session` and `browser_idle_secs`, next to the existing `shutdown_browsers`. Turn-end release was already done by `BrowserTurn`, so it is unchanged.
