# Unit-test validate_fields in ocean-cli extension_author.rs (#1618)

- worktree: factory/1618-ocean-cli-extension-author-rs-un-cbb338
- date: 2026-12-18
- time: 13:09 UTC
- agent: glm-studio (claude sonnet) on studio (factory run ocean-1618-cbb338, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-cli
- validation: `cargo test --locked -p ocean-cli validate_fields` (9 passed, 0 failed), `cargo test --locked -p ocean-cli --bins extension_author::` (17 passed, 0 failed), and `rustfmt --check --edition 2021 crates/ocean-cli/src/extension_author.rs` (passed).

Added direct unit tests (test-only, no production code edits) for `validate_fields` in `ocean-cli/src/extension_author.rs`, building `PluginManifest` values in memory via two small helpers (`valid_manifest`, `declared_tool`):
- accepts a valid manifest, and an `input_schema` object without `type`.
- rejects whitespace `version`, empty `entry`, empty `tools`, duplicate tool names, a string `input_schema`, and `input_schema` `{"type":"string"}`, each asserting the error names the problem.
- a bad tool name error names its position as `tool #2`.
