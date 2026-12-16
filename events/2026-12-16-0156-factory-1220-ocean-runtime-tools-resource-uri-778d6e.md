# Test resource URI helpers (#1220)

- date: 2026-12-16
- time: 01:56 EST
- worktree: factory/1220-ocean-runtime-tools-resource-uri-778d6e
- agent: codex-rt (codex) on maj
- type: tests
- area: ocean-runtime tools/resource_uri.rs
- validation: `cargo test -p ocean-runtime resource_uri` passed all 16 tests. The file passed `rustfmt --edition 2021 --check`.

Added direct tests for scheme syntax, kind lookup, token boundaries and errors, and path limits for all five resource kinds. Production code is unchanged.
