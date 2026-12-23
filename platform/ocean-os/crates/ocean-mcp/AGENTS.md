# Ocean MCP

## Purpose

Connect Ocean to external MCP servers, and expose the local daemon to MCP hosts.

## Ownership

- The library owns MCP client transports and the runtime capability adapter.
- `src/provider/brave_search.rs` adapts the configured `brave_web_search` tool
  to bounded search hits and classifies errors without forwarding diagnostics.
  HTTP connections selected as search recipients refuse redirects. Other MCP
  connections use their existing redirect policy.
- `src/bin/ocean_mcp.rs` owns the `ocean-mcp serve` stdio bridge and read-only
  `doctor` command. `src/bin/ocean_mcp/tests.rs` checks its daemon projections.
- `fake_server` is a test fixture, not the user-facing server.

## Local Contracts

- The bridge uses only a numeric loopback HTTP daemon origin, without redirects,
  proxy inheritance, credentials, operator headers or automatic mutation retries.
  It does not start a daemon, configure a host or install itself.
- Human join/post bodies carry no author/member identity. The daemon derives
  attribution and enforces room membership, agent authority and permissions.
- Local rosters use room participants; every shared access state uses only the
  daemon's access members. Preserve empty shared rosters and visible read errors.
- Room inspection composes snapshot, bindings, resource metadata and slot status
  from their actual read routes. The migration `/inspect` route is not an agent
  execution summary. Missing reads must not become "no authorized agents".
- A room read without a cursor holds the newest messages (`tail=true`);
  `before_seq`/`prev_seq` page back and `after_seq`/`next_seq` forward, never both
  at once. An older daemon ignores the backward reads and sends no `prev_seq`:
  refuse that answer, do not label a prefix as the newest messages. Preserve
  thread/session links and room/session cursors.
- Project stdio uses a clean child environment and an explicit project cwd.
  The turn lease cancels I/O and waits for the direct child to be reaped.
  Verify with `cargo test --locked -p ocean-mcp --lib project_stdio`.
- Bound stdio frames, HTTP replies and tool output; an oversized page is an error,
  never silently truncated JSON. Only allowed metadata crosses projections.
- External HTTP transport replies share the 16 MiB stdio message ceiling:
  reject oversized Content-Length and enforce a running byte cap for JSON,
  errors and SSE before parsing. SSE framing/comments count toward the total
  reply cap, bounding unfinished events and per-response queued data. Deliver
  complete SSE events immediately, without waiting for EOF; later stream errors
  cannot retract events already delivered.
  Reject invalid UTF-8 JSON/error bodies; retain the HTTP status in error-body
  size, decoding and read failures, including those returned by the initialized
  notification acknowledgement.
- HTTP sends submit tracked background POSTs so a silent server or open SSE
  stream cannot block the client I/O loop. Bound connection establishment to
  10 seconds and each POST to the client's request timeout (30 seconds by
  default); route request POST errors only to their matching id, and abort
  outstanding POSTs on transport close/drop. Never retry.
- The required initialized notification awaits HTTP POST acceptance/error through
  a completion acknowledgement owned by the tracked POST, without blocking the
  client I/O loop. Completion uses the same per-POST deadline. Other unacknowledged
  notification failures remain logged. Synchronous transports acknowledge their
  send result and preserve returned errors.
- Dropping the last client or transport aborts pending HTTP acknowledgements.
  Cancelling an initialize caller while retaining its client does not abort the
  individual POST; the existing per-POST deadline still bounds that work.
- Direct prompt execution is unavailable through MCP: omit `ocean_prompt` from
  discovery and refuse direct calls before any daemon request. Reintroducing it
  requires bounded submitter-owned permission decisions, cancellation and outcome
  handling; never use the daemon's legacy unbound permission exception.
- Never auto-join, post, retry or change credentials after an error.
- An error returned by client transport send/recv is terminal, including a
  returned send error that also completes a notification acknowledgement. Stop
  outbound admission, fail all pending requests with a bounded diagnostic from
  the original error chain, and discard queued messages without replay. JSON-RPC
  response errors and background HTTP POST failures stay with their original
  caller. Complete waiters before best-effort transport cleanup, which is
  bounded to one second.

## Work Guidance

- Development build: `cargo build --locked -p ocean-mcp --bin ocean-mcp`. Configure the MCP
  host with that executable's absolute path and `serve` as its argument.
  Windows produces `ocean-mcp.exe`; `--daemon` can select another loopback port.
- Desktop candidates bundle this executable beside the daemon and verify its
  stdio connection in disposable state. The npm package does not distribute it.
  Building or bundling is not stable publication, host setup or two-machine
  acceptance. Existing host configurations are not modified by this crate.

## Verification

- `cargo test -p ocean-mcp --test web_search_connect` checks that disabled web search servers are skipped and cross-origin redirects are not followed.
- `cargo test --locked -p ocean-mcp client::tests` covers raw tool result preservation, request parameters, and expired deadlines using loopback HTTP.
- `cargo test -p ocean-mcp --test jsonrpc_wire` checks outgoing JSON, error formatting and response ID mismatches.
- `cargo test -p ocean-mcp provider::` includes direct project connection coverage for pre-cancelled and missing-command launches.

- `cargo test --locked -p ocean-mcp`
- `cargo clippy --locked -p ocean-mcp --all-targets -- -D warnings`
- `cargo xtask docs-check`
- A read-only actual stdio invocation against the running daemon verifies live
  projections separately from fixture tests; it must not invoke write tools.

## Child devlog Index

- None.
