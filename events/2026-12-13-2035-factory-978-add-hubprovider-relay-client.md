time: 2026-12-13 20:35 UTC
agent: codex (codex)
worktree: factory/978-add-hubprovider-relay-client-and-57134e
type: feature
area: Ocean hub provider relay

Add the ocean-hub provider client with bearer-key authentication, bounded
NDJSON event streaming, cancellation, strict redirect handling, dropped-stream
detection, and dynamic-tool routing through the hub.

Validation: `cargo test -p ocean-protocol hub` passed (10 tests),
`cargo clippy -p ocean-protocol` passed, and formatting passed.
