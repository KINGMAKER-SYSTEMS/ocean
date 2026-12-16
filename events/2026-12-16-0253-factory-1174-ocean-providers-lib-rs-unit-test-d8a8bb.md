# Test local model tag helpers (#1174)

worktree: factory/1174-ocean-providers-lib-rs-unit-test-d8a8bb
date: 2026-12-16
time: 02:53 UTC
agent: codex-rt (codex)
type: tests
area: ocean-providers

Added direct tests for Hugging Face repositories, registry tags, model names,
quantization variants, and endpoint comparisons. The current implementation
keeps the colon in qwen3:8b despite the example in the tag_name comment.

Validation: cargo test --locked -p ocean-providers --lib local_model_tag_tests
passed all five tests. Rustfmt passed for src/lib.rs.
