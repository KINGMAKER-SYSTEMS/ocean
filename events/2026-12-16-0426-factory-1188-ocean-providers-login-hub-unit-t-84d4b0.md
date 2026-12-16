# Cover login hub key and URL validation (#1188)

- worktree: factory/1188-ocean-providers-login-hub-unit-t-84d4b0
- date: 2026-12-16
- time: 04:26 UTC
- agent: codex-rt (codex) on rt-server-2
- type: test
- area: platform/ocean-os/crates/ocean-providers
- changes: Test blank and visible ASCII keys, invalid header characters, and URL rejection for backslashes and internal spaces. Check that errors omit the input URL.
- validation: cargo test -p ocean-providers --test login_hub passed all 7 tests. Rustfmt passed. Targeted Clippy passed with four existing warnings in src/lib.rs that fail under -D warnings.
