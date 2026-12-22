# Unit-test project_command::catalog wrapper

- worktree: factory/2277-ocean-agent-project-command-rs-u-3af40b
- date: 2026-12-21
- time: 14:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent project_command.rs (#2277)
- validation: `cargo test -p ocean-agent --lib project_command`.

Adds tests calling catalog() directly: granted root lists /deploy (and expand accepts it), ungranted root lists nothing, invalid ocean.toml errors. Test-only.
