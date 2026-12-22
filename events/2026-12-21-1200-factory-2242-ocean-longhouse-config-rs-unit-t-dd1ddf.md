# Unit-test LonghouseConfig::from_env and bearer_token

- worktree: factory/2242-ocean-longhouse-config-rs-unit-t-dd1ddf
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse tests (#2242)
- validation: `cargo test --locked -p ocean-longhouse --test config_from_env`; `cargo fmt -p ocean-longhouse -- --check`.

Adds tests/config_from_env.rs, one sequential test covering from_env parsing/defaults and bearer_token. No production code changes.
