# ocean-agent-sdk: direct unit tests for reject_duplicate_keys

- worktree: factory/1535-ocean-agent-sdk-extension-lifecy-c15fff (off main 4f095719)
- date/time: 2026-12-17 22:47 UTC
- agent: qwen4 (AgentsWorld factory run ocean-1535-c15fff, issue #1535)
- type: test
- area: platform/ocean-os/crates/ocean-agent-sdk

- `extension_lifecycle.rs` tests: the private duplicate-key rejecter was only reached through
  `decode_frame`. Added six direct unit tests calling `reject_duplicate_keys`: distinct top-level
  keys Ok; duplicate top-level keys Err(InvalidFrame); duplicates in a nested object and inside an
  array element Err; the same key in sibling objects Ok; trailing bytes after the value
  Err. Test-only change, no production code touched.
- Validation (studio): `cargo test -p ocean-agent-sdk reject_duplicate_keys` from platform/ocean-os:
  6 passed, 0 failed. `cargo fmt -p ocean-agent-sdk -- --check` clean;
  `cargo clippy -p ocean-agent-sdk --all-targets -- -D warnings` clean. No dependency changes.
