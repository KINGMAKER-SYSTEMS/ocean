# Test lossless resource resolution (#1839)

- date: 2026-12-19
- time: 08:33 EST
- worktree: factory/1839-ocean-runtime-resource-uri-rs-un-7395d1
- agent: codex-rt (codex)
- type: tests
- area: ocean-runtime tools/resource_uri.rs
- validation: `cargo test -p ocean-runtime resource_uri::` passed all 20 tests. File-level rustfmt check passed.

Covered text equivalence, preservation of invalid UTF-8 bytes, and empty input.
