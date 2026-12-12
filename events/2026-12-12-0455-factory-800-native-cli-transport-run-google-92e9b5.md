# Add Antigravity native CLI transport

- date: 2026-12-12
- time: 04:55 UTC
- agent: codex-rt (codex)
- worktree: factory/800-native-cli-transport-run-google-92e9b5
- type: feature
- area: Ocean OS protocol native CLI transport (#800)

Ocean sends Antigravity turns to `agy` over stream-json and collects text,
tool activity, and usage. The transport removes API keys from the child
environment and gives the process five seconds to exit after a result.
A synthetic executable and fixture cover the subprocess boundary, terminal
notices, and completion.

Validation passed with `cargo test -p ocean-protocol native_cli --locked`
(17 tests), `cargo fmt -p ocean-protocol -- --check`, and
`cargo clippy -p ocean-protocol --all-targets --locked -- -D warnings`.
