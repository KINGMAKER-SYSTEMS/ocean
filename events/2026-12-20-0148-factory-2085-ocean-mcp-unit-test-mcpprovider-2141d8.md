# Cover web search MCP connection guards

- worktree: factory/2085-ocean-mcp-unit-test-mcpprovider-2141d8
- date: 2026-12-20
- time: 01:48 EST
- agent: ocean-ec
- type: test
- area: ocean-mcp (#2085)
- validation: `cargo test -p ocean-mcp --test web_search_connect` passed (2 tests); Rustfmt and targeted Clippy checks passed.

Added loopback tests that call `McpProvider::connect_for_web_search` directly and verify that disabled servers receive no request and cross-origin 307 redirects are not followed. Both cases yield no tools; production code is unchanged.
