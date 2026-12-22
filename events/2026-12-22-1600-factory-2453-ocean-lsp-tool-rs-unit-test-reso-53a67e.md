# Unit-test LspTool::resolve_file directly

- worktree: factory/2453-ocean-lsp-tool-rs-unit-test-reso-53a67e
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-lsp tool.rs (#2453)
- validation: `cargo test --locked -p ocean-lsp resolve_file`; `cargo fmt -p ocean-lsp --check`.

Added tests in the `tool.rs` tests module that call `resolve_file` directly: absolute path kept, relative path joined to cwd, and a missing or non-string `file` returns "missing 'file'". No production code changed.
