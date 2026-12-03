time: [11:23 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-513-cec513, attempt 1]
worktree: [factory/513-ship-permission-gated-web-search-cec513]
type: [feature]
area: [ocean-agent] [ocean-mcp] [ocean-runtime]

Issue #513. Configure one to three named Brave MCP search recipients in
`ocean.toml`. The normal turn registry exposes `web_search` with permission
gating and the existing Room and exact-name admissions. The description names
the recipients in fallback order. Outage, rate limiting, and malformed results
permit fallback. A valid empty result or a rejection ends the search. Calls
share a 12-second budget with up to five seconds per recipient. The result
identifies the serving provider and includes bounded source citations that
preserve document fragments and remove URL credentials.

Design reference: [OMP port map, Web / external / media](../platform/ocean-os/docs/specs/2026-07-03-omp-port-map.md#web--external--media--profile-tuiacp-browser-ocean-has-its-own-cef-direction),
audited upstream revision `03c48d073bd4849726cc14750b5aecfa310bdf26`.
Existing donor notices apply to the referenced upstream material.

Validation from `platform/ocean-os` with Rust 1.97.0. Scripted MCP fixtures
used local pipes, synthetic queries, and no keys.

- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-agent --lib tests::web_search::` passed 9 tests.
- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-agent --lib config::tests::` passed 12 tests.
- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-runtime --lib tools::citation::` passed 2 tests.
- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-mcp --lib send_failure` passed 2 tests.
- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-mcp --lib client::tests::read_failure_reaches_pending_caller_with_original_context` passed 1 test.
- `cargo +1.97.0 test --locked --offline -j 4 -p ocean-mcp --lib transport::tests::http_failure_status_uses_transport_metadata` passed 1 test.
- `cargo +1.97.0 build --locked --offline -j 4 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- `cargo +1.97.0 clippy --locked --offline -j 4 -p ocean-agent -p ocean-runtime -p ocean-mcp --all-targets --no-deps` passed with warnings confined to unchanged files.
- `cargo +1.97.0 clippy --locked --offline -j 4 -p ocean-mcp --all-targets --no-deps -- -D warnings` passed.
- `cargo +1.97.0 run --locked --offline -j 4 -p xtask -- docs-check` passed.
- Changed Rust files passed `rustfmt --check`. Workspace `cargo +1.97.0 fmt --all -- --check` reports differences confined to six unchanged files.
