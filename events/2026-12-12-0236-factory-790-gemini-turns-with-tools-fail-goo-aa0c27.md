# Gemini tool schema compatibility

- date: 2026-12-12
- time: 02:36 UTC
- agent: codex-rt (codex)
- worktree: factory/790-gemini-turns-with-tools-fail-goo-aa0c27
- type: fix
- area: Ocean OS Google provider request encoding (#790)

The Google encoder copies supported Gemini Schema fields recursively, dropping
unsupported keywords from nested tool parameters. Zero-argument declarations
omit the parameters field.

Validation: `cargo test --locked -p ocean-protocol --lib providers::google::tests`
passed 34 tests, including checks for nested keyword removal, retained schema
fields, unchanged shared tool definitions, and zero-argument declarations.
`cargo fmt -p ocean-protocol -- --check` passed.
`cargo clippy --offline --locked -j 4 -p ocean-protocol --lib --tests -- -D warnings` passed.
