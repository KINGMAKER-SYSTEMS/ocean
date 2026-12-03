time: [06:35] [03-12-26] America/New_York (11:35 UTC)
agent: [codex]
worktree: [factory/527-bound-native-config-bootstrap-be-c74ebf]
type: [fix]
area: [surface] [native]

Issue #527 gives native proxy config and shell IPC separate one-second
deadlines. The proxy deadline covers both fetch and JSON body reading.
Proxy failure or timeout starts IPC, and IPC failure or timeout reaches the
existing native endpoint error view before either Surface view mounts.

Validation

- Eight `endpoint_bootstrap` tests passed via `cargo +1.97.0 test --offline
  endpoint_bootstrap` in a temporary harness using the repository's resolver
  and routing tests with cached dependencies.
- `cargo fmt -p ocean-surface-ui -- --check` and `git diff --check` passed.
  Workspace-wide formatting reported existing Ocean OS diffs.
- Surface's Cargo test, WASM check, Clippy, and Trunk build were blocked by
  crates.io DNS and missing offline dependencies. The standalone Tauri check
  was blocked by missing offline `git2`. Live WebView acceptance is unverified.
