# Quant rewrites preserve local model sizes

- date: 2026-12-13
- time: 05:36 UTC
- worktree: factory/919-add-quant-rewrite-helpers-and-th-45aaf9
- agent: codex
- type: fix
- area: platform/ocean-os (ocean-providers)

Added quantization spelling detection and tag rewriting that preserves model
size and unrelated variant parts. Local picker labels now render oQ4e variants
consistently, including oMLX MTP spellings.

Validation: `cargo test -p ocean-providers --locked`.
