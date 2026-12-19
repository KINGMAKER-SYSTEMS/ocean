# Binding registry revocation and eviction tests (#1837)

- worktree: factory/1837-ocean-observatory-binding-rs-uni-04b729
- date: 2026-12-19
- time: 13:33 UTC
- agent: codex-rt (codex)
- type: test
- area: ocean-observatory binding registry
- validation: `cargo test -p ocean-observatory binding::` passed all 9 tests. Rustfmt passed.

Added coverage for repeated and unknown revocations, consumption after revocation,
selective eviction at the TTL boundary, cleanup on issue, and fresh token retention.
