# Direct local context parser tests (#1213)

- worktree: factory/1213-ocean-protocol-local-context-rs-4b5938
- date: 2026-12-16
- time: 01:26 EST
- agent: codex-rt (codex) on maj
- type: tests
- area: platform/ocean-os/crates/ocean-protocol
- Added six offline tests for listing precedence, token bounds, llama.cpp settings, Ollama runner lists and context selection, and canonical names.
- validation: `cargo test -p ocean-protocol local_context` passed all 14 tests. The changed Rust file passed rustfmt.
