# ocean-oauth lib.rs unit test for OAuthProvider::auth_json_key (#1676)

- worktree: factory/1676-ocean-oauth-lib-rs-unit-test-oau-7a4714
- date: 2026-12-19
- time: 05:08 UTC
- agent: glm-rt (claude sonnet) on rt-server-1 (factory run ocean-1676-7a4714, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-oauth
- validation: `cargo test --locked -p ocean-oauth --lib auth_json_key` (from `platform/ocean-os`) passed: 1 passed, 0 failed, 80 filtered out; `cargo fmt -- --check crates/ocean-oauth/src/lib.rs` passed; `cargo clippy --locked -p ocean-oauth --lib --tests` exited 0 with no warnings.

Test-only change: added `auth_json_keys_are_pinned_distinct_and_round_trip` to the existing `status_tests` `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-oauth/src/lib.rs`. The test pins `OAuthProvider::auth_json_key` to the exact auth-JSON block names ("claude-code", "openai-codex", "openai-chatgpt") so renaming one cannot silently orphan saved logins, asserts the three keys are pairwise distinct, and re-asserts every provider round-trips through `label()`/`from_label()`. No production code, credentials, or network involved. Appended a dated devlog entry in `crates/ocean-oauth/AGENTS.md`.
