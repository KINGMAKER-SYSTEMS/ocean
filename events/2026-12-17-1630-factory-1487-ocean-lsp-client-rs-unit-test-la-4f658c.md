# Unit-test language_id and known_extensions in ocean-lsp client.rs (#1487)

- worktree: factory/1487-ocean-lsp-client-rs-unit-test-la-4f658c
- date: 2026-12-17
- time: 16:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-lsp
- validation: `cargo test --locked -p ocean-lsp language_id` (2 passed) and
  `cargo test --locked -p ocean-lsp known_extensions` (1 passed), run from
  platform/ocean-os; `cargo fmt --check -p ocean-lsp` clean.

Added three tests to the existing `mod tests` in `ocean-lsp/src/client.rs`
that call `language_id` and `known_extensions` directly: every extension arm
(including mts/cts and mjs/cjs), plaintext fallback (no extension, unknown,
uppercase `.RS`), and the 11 known extensions with json/toml/md excluded.
No production code changed.
