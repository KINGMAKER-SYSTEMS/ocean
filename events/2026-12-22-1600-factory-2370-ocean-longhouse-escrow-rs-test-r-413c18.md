# Test Revoker::warn on unknown, released and revoked titles

- worktree: factory/2370-ocean-longhouse-escrow-rs-test-r-413c18
- date: 2026-12-22
- time: 16:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-longhouse escrow (#2370)
- validation: `cargo test --locked -p ocean-longhouse --test escrow_warn_edges` (4 passed); `rustfmt --check --edition 2021 crates/ocean-longhouse/tests/escrow_warn_edges.rs`.

Adds `crates/ocean-longhouse/tests/escrow_warn_edges.rs`, which calls the public `Revoker::warn` directly. It covers an unknown title (`UnknownTitle`), a released and a revoked title (`Ok(0)` with strikes unchanged), and a wrong key on an unknown id (`Unauthorized`, checked before existence). No `src/` changes.
