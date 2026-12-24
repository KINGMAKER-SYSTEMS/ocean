# Make the tests of every package pass

- worktree: feat/test-every-package
- date: 2026-12-24
- time: 01:12 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: fix
- area: ocean-os tests of all packages, ocean-mcp SSE line ends, soak, docs-check (#1688, #1689, #1690, #2335, #2410)
- validation: VALIDATION

CI tests 7 of 32 packages. This is the first of three steps towards testing all of them: every test that `cargo test --locked --workspace` runs passes, on Linux and on a Mac, also on a busy one.

- ocean-mcp: an event from an MCP server that ends its lines with CR alone now arrives at once. It used to wait for the next byte, which a quiet server never sends. Every line end goes to the parser as LF, and the held CR is gone.
- The default soak covers all four kinds of fault instead of two, and no longer sleeps between them. `long_soak` keeps real time.
- Tests that failed only on a busy machine: four git lookups of the project list, the turn of 105 rounds, the model picker's polling and the local timing probe. Their limits no longer measure how busy the machine is.
- Tests that start a real daemon take its address from `tests/loopback/mod.rs`. They used to bind a free port, close it and hand it over. On macOS a daemon started at that moment by another test could inherit the socket and keep the port.
- `docs/ignored-tests.txt` names each of the 21 ignored tests and why. `cargo xtask docs-check` refuses an ignored test that is missing there, a line without a test or a reason, and more than ten tests that wait for a repair.
- Three ignored ocean-tui "tests" only printed a listing and are gone.
