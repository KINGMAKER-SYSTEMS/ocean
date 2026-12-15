time: 2026-12-15 03:35 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
worktree: factory/1092-ocean-runtime-bash-safely-tokeni-a7b858
type: feat
area: Ocean OS ocean-runtime bash minimizer classification

Added a strict, conservative single-command tokenizer
(`tools::bash::tokenize_simple_command`) and `tools::bash::minimizer_argv` so
`ocean-runtime` M2 command-output minimization classifies simple single-command
`bash` `command` strings (without altering `bash -lc` execution) in addition to
explicit `argv` calls. Fails closed (`None`) on any shell metacharacter,
operator, expansion, compound syntax, control character, unclosed quote, empty
command, or leading `VAR=val` env assignment. Updated `output_economy.rs`,
`capability.rs` comments, `crates/ocean-runtime/AGENTS.md`, and unit/e2e tests
covering simple commands, rejected metacharacter/compound commands, artifact
recovery, and raw preservation in live events and saved transcript history.

Validation:
- `cargo test --locked -p ocean-runtime --lib tools::bash::tests` (4 passed)
- `cargo test --locked -p ocean-runtime --lib output_economy::tests` (12 passed)
- `cargo test --locked -p ocean-runtime --test m2b_command_minimization` (1 passed)
- `cargo test --locked -p ocean-runtime --test tools_smoke bash` (6 passed)
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring bash` (3 passed)
- `cargo clippy --locked -p ocean-runtime --lib --test m2b_command_minimization` (clean)
- `rustfmt --edition 2021 --check` on edited Rust files (clean)
