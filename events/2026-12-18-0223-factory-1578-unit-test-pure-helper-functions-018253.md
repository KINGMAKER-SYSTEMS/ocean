# Unit-test pure helper functions in ocean-daemon (#1578)

- worktree: factory/1578-unit-test-pure-helper-functions-018253
- date: 2026-12-18
- time: 02:23 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on studio (factory run ocean-1578-018253, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `rustfmt --check --edition 2021` on all 7 modified files (pass); `cargo test --locked -p ocean-daemon --bin ocean-daemon -- cors::tests:: device_actions::ssh::tests:: extension_registry::tests::validate_resource_id_ extension_registry::tests::validate_bounded_string_ harness_profile::tests:: host_guard::tests::split_host_ hub_relay::tests::provider_from_wire_ hub_relay::tests::oauth_blocks_ longhouse_turn_preparation::tests::` from `platform/ocean-os` (33 passed, 0 failed).

Added direct unit tests (no production code edits) for pure validation, parsing, and formatting helpers across seven `ocean-daemon` modules as part of #1559:
- `src/cors.rs`: `is_trusted_origin_str` (built-in loopback/extension/Tauri origins, extra allowlisted origins including ASCII case-insensitivity, untrusted/malformed origins).
- `src/device_actions/ssh.rs`: un-gated `#[cfg(test)] mod tests` from Unix-only (keeping `#[cfg(unix)]` on the shell/stub tests) and expanded `valid_alias` and `quote_remote_word` coverage (plain words, spaces, embedded single quotes, empty string, leading dashes, whitespace, shell metacharacters, length boundaries).
- `src/extension_registry.rs`: `validate_resource_id` and `validate_bounded_string` (boundary byte lengths including multi-byte UTF-8, control characters, disallowed characters, valid inputs).
- `src/harness_profile.rs`: `command_minimization_disabled` (`None`, falsy/truthy values, case and whitespace handling).
- `src/host_guard.rs`: `split_host` (hostnames and IPv4/bracketed IPv6 literals with and without ports, trailing dot normalization, invalid authorities).
- `src/hub_relay.rs`: `provider_from_wire` (all 20 wire providers and unknown/malformed strings) and `oauth_blocks`.
- `src/longhouse_turn_preparation.rs`: `push_one_line` (empty/whitespace collapsing, newline stripping, appending onto non-empty blocks, and `CONSULT_DESCRIPTION_MAX_CHARS` ellipsis truncation).
