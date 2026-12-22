# Unit-test native_cli_status Unavailable and key short-circuit paths

- worktree: factory/2245-ocean-providers-native-cli-rs-un-ba8ada
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-providers tests (#2245)
- validation: `cargo test --locked -p ocean-providers --test native_cli_status` from platform/ocean-os.

Adds tests/native_cli_status.rs covering Unavailable without a CLI, Ready via XAI_API_KEY / CURSOR_API_KEY without running the CLI, and a provider with no native CLI. No production code changes.
