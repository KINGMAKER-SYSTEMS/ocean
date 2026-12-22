# ocean-providers: unit-test login_hub::healthy against a local HTTP fixture

- worktree: factory/2325-ocean-providers-login-hub-rs-uni-cb5511
- date: 2026-12-22
- time: 00:16 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-providers/src/login_hub.rs, platform/ocean-os/crates/ocean-providers/AGENTS.md
- validation: `cargo test --locked -p ocean-providers login_hub` (4 new lib tests pass); `cargo clippy --locked -p ocean-providers --lib --tests`; `cargo fmt`.

Adds a test-only `#[cfg(test)] mod tests` to login_hub.rs (issue #2325). A std TcpListener on 127.0.0.1:0 serves one raw HTTP response, and the tests check: 200 makes `healthy` return true and the probe path is /health; 503 returns false; a port that was bound and then dropped returns false; and a true result stays cached for the same base_url after the server is gone. Each test uses its own port because the cache is a process-wide static. Runtime behaviour does not change.
