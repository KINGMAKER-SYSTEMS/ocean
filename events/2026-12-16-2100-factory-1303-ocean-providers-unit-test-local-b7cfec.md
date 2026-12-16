# local_model_label_with_quant unit tests (#1303)

- worktree: factory/1303-ocean-providers-unit-test-local-b7cfec
- date: 2026-12-16
- time: 21:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-providers/src/lib.rs

Added tests pinning local_model_label_with_quant labels for Some(quantization)
and Hugging Face GGUF tags (-GGUF/_GGUF strip, oq4e spellings to oQ4e). No
production code changed.

Validation: `cargo test -p ocean-providers local_model_label_with_quant`.
