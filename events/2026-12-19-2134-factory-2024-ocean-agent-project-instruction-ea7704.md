# Direct project instruction boundary tests (#2024)

worktree: factory/2024-ocean-agent-project-instruction-ea7704
date: 2026-12-19
time: 21:34 UTC
agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
type: tests
area: ocean-agent

Added direct coverage for nearest Git marker resolution, the no-marker cwd fallback, and cwd-to-root traversal. Confined reads now have direct tests for boundary rejection, missing files, and successful bounded reads. No production behavior changed.

Validation: `cargo test -p ocean-agent project_instruction:: --locked` passed all 8 module tests. The changed Rust file passed the Rust 2021 formatting check, and `cargo clippy -p ocean-agent --lib --locked` passed.
