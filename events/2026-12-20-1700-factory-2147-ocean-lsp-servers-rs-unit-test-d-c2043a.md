# Unit-test ocean-lsp detect and binary_on_path

- worktree: factory/2147-ocean-lsp-servers-rs-unit-test-d-c2043a
- date: 2026-12-20
- time: 17:00 EST
- agent: ocean-claude
- type: test
- area: ocean-lsp (#2147)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-lsp --test detect`.

New integration test `tests/detect.rs` (single `#[test]`, mutates and restores `PATH`) calls `ocean_lsp::detect` and `servers::binary_on_path` against a fake bin dir holding an empty `gopls`, an empty dir, and an unset `PATH`.
