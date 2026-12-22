# Unit-test `is_http_base_url` in ocean-agent config directly

- worktree: factory/2400-ocean-agent-config-rs-unit-test-99f186
- date: 2026-12-22
- time: 01:21 EST (06:21 UTC)
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: ocean-os ocean-agent config voice.stt (#2400)
- validation: `cargo test -p ocean-agent --lib is_http_base_url` (1 passed; 554 filtered); `cargo fmt -p ocean-agent -- --check` clean.

Added a test in `config.rs`'s `tests` module that calls `is_http_base_url` directly with the seven cases from the issue: accepted `http://local`, `https://api.openai.com/v1`, `http://127.0.0.1:8080`; rejected `ftp://host`, `file:///tmp/x`, `not a url`, and empty string.
