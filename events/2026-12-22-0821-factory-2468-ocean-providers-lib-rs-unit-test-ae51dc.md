# Unit-test auth_file_key() directly

- worktree: factory/2468-ocean-providers-lib-rs-unit-test-ae51dc
- date: 2026-12-22
- time: 08:21 UTC
- agent: qwen4-codex (codex qwen4-uncensored:35b-a3b-q4km)
- type: test
- area: ocean-os ocean-providers src/lib.rs (#2468)
- validation: `cargo test -p ocean-providers auth_file_key` (2 passed, 0 failed)

Added two tests in the existing `mod tests` of `ocean-providers/src/lib.rs` that call `auth_file_key` directly with `serde_json::json!` synthetic values: lookup order (`/providers/{p}/api_key` beats `/{p}/api_key` beats `/{p}/key`, missing provider returns None) and trimming/blank/non-string handling (`" tok "` trims to `"tok"`, `"   "` and numeric values return None). No src changes; `cargo fmt -p ocean-providers --check` clean.
