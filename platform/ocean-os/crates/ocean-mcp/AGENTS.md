# Ocean MCP

## Purpose

Connect Ocean to external MCP servers, and expose the local daemon to MCP hosts.

## Ownership

- The library owns MCP client transports and the runtime capability adapter.
- `src/servers.rs` holds the configured servers, their connections and their
  states as one capability provider. `src/tool.rs` is one of their tools,
  `src/project.rs` the server of a project for one turn.
- `src/servers/brave_search.rs` adapts the configured `brave_web_search` tool
  to bounded search hits and classifies errors without forwarding diagnostics.
  HTTP connections selected as search recipients refuse redirects. Other MCP
  connections follow them only within the configured origin, and never when the
  address, a header or a sign-in holds a login.
- `src/login.rs` keeps the logins of tool servers in `<config_dir>/mcp-logins.json`
  and renews them. `src/login/sign_in.rs` is how the owner makes one, begun with
  `McpServers::begin_sign_in`. `src/servers/owner.rs` is what the owner asks of the
  running servers: a sign-in in the background, a sign-out, a test, a new try. The
  port and page the browser returns to are those of `ocean-oauth`, the private and
  whole file those of `ocean-providers`.
- `src/result.rs` maps a `tools/call` result onto Ocean's content model.
- `src/bin/ocean_mcp.rs` owns the `ocean-mcp serve` stdio bridge and read-only
  `doctor` command. `src/bin/ocean_mcp/tests.rs` checks its daemon projections.
- `fake_server` is a test fixture, not the user-facing server.

## Local Contracts

- Each configured server has one task that connects, lists and reconnects after
  1 second, doubling to 5 minutes. Nothing else opens a connection, and nothing
  waits for one except a turn while a server starts for the first time: 10
  seconds (`wait_for_start`; `tools` itself never waits), or until the first
  attempt has ended if its agent names a tool of that server
  (`wait_for_server_of`). A named tool of a server that never listed any is
  missing, not unknown (`may_still_list`).
- A server that is down keeps its tools, with the same text in the same order.
  Tools are sorted by server and name, since a server may list them differently
  after a restart. A call to a server that is down says why it did not run. An
  entry that changes but means the same server (`McpServerConfig::target`) keeps
  the tools it still allows until the server lists them anew.
- A tool holds its server, not a connection. Each call runs once, on the
  connection there is at that moment (`servers::send`). A connection that is given up lives on
  until the calls that use it end, and the task of a changed or removed entry
  until the turns that still have its tools end.
- A lost program is noticed when its output ends, a lost HTTP server when it
  turns a call away; listing the tools then shows whether it is really gone. A
  timeout or a JSON-RPC error is no loss.
- Errors reach the model, the transcript and the status route. They never hold a
  command or the path, query or login of an address, which may be a key; the name
  of the entry says which server it is. A redirect names at most the origin, and
  what a server wrote about a refused request loses the words of our address and
  headers.
- `ocean.toml` is read and its entries are checked in ocean-agent, with
  `McpServerConfig::check`, which quotes nothing of the entry.
  `McpServers::apply` takes the entries that passed and the names of those that
  did not; a refused one is down with the reason and keeps the tools it had.
  `headers` may hold only `${NAME}` with a word before it. A server program gets
  `BASIC_ENV` and the variables in its `env`.
- A server program's stdin has a writer task of its own, so a server that is
  busy and does not read cannot keep its answers from being taken.
- An answer has an id and a `result` or an `error`. A server numbers its own
  requests as it likes, also with the number of a call of ours. Reply to `ping`;
  refuse every other server request with -32601 and name it in the results of
  the calls that ran meanwhile. A server's words stand inside a sentence of
  Ocean's only through `result::token`.
- The handshake accepts protocol versions 2025-06-18, 2025-03-26 and 2024-11-05,
  and names any other in the error. The oldest stays because common servers that
  run as a program speak nothing newer. Version 2025-03-26 may send several
  messages as one array.
- A tool call waits `timeout_secs` of its server, else the general tool limit;
  handshake and lists wait 30 seconds. `execute_timeout` adds 5 seconds, so that
  the call itself reports the time limit. A caller that stops waiting, at its
  limit or because the turn was stopped, sends `notifications/cancelled`. Only
  a request that was sent is cancelled, and `initialize` never is.
- After the handshake every HTTP request carries `MCP-Protocol-Version` and the
  session id. A 404 to a request with a session id means the server did not run
  it. The server's task then opens one new session for all callers, as a new
  `McpClient` that nobody sees before its handshake has ended, and the request is
  sent once more over that. A 401 to a request with a login from a sign-in says
  the same; the request is sent once more with a renewed login. Nothing else is
  ever sent twice.
- A 401 means "needs a sign-in" when the entry holds no login of its own (a header
  or a user in the address), else "login rejected". The transport marks it with
  `SignInNeeded`, so the error of a call names it too. A server that lists its tools
  for everybody but refuses a call keeps its connection and is `needs_sign_in` until
  a call works or a sign-in opens a new connection.
- A login belongs to one server address, the whole of it, and goes only there. Its
  refresh token goes only to the token endpoint that the sign-in server named when
  the owner agreed. Requests to sign-in servers follow no redirect. Tokens have no
  `Debug`, and no error quotes the file, a token reply or a rejected token.
- A renewal holds a lock file for that login, over all Ocean processes, and runs on
  a task of its own, so a stopped call cannot lose a refresh token that counts only
  once. The daemon waits for it before it ends (`finish_login_renewals`), last of all,
  because the connections go on until then. The new login is saved before it is used. A sign-in server that refuses it
  ends the login: it leaves the file, and the server needs a sign-in. Only the codes
  in `login::FINAL` are a refusal, whatever the HTTP status. Any other failure keeps
  the login.
- A sign-in follows MCP 2025-06-18 and 2025-03-26: RFC 9728, 8414, 7591, 8707 and
  9207. What a server says about itself counts only if it names the address that was
  asked, and a sign-in server only if it names itself and supports PKCE with S256.
  All addresses must be HTTPS. Only a server on this machine may name addresses on
  this machine, and those may be HTTP.
- Of each server only the last sign-in is kept, in memory. A new one or a sign-out
  ends one that still waits, and so does `apply` if the entry is gone, refused or has
  another address. One that was ended saves nothing: `login::edit` looks at that under
  the lock of the file. A sign-out tells the sign-in server nothing.
- A sign-in has `succeeded`, and a sign-out returns, once the server that has this
  name now was connected to anew, or after 10 seconds. `Server::connect_again` counts
  the requests to connect and `State::attempt` says which of them a state is the
  outcome of, so a state from before the request is never taken for the answer.
- `retry` wakes the task of a server that is not ready; it never opens a connection
  itself and leaves a ready one alone. `test` also has a ready server list its
  tools, and calls it down if it does not, even if its task has not noticed yet. If
  the tools differ from the known ones, the task lists them again, for the chats too.
- A server with `tools.listChanged` gets one GET stream, opened after the
  handshake and reopened after 1 second, doubling to 5 minutes. A 405 or any
  other refusal ends it.
- Structured data becomes JSON text unless a text block already holds it. Links
  and embedded text are text. Audio and embedded files go to
  `AgentToolResult.files`. All text counts toward the cap of one call.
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
  10 seconds and each POST to its caller's time limit. A POST error, or a reply
  that ends without the answer, goes only to the caller of that request, as a
  typed error beside the message stream, so no server can imitate one. Abort
  outstanding POSTs on transport close/drop, and a POST whose caller is gone.
- The required initialized notification awaits HTTP POST acceptance/error through
  a completion acknowledgement owned by the tracked POST, without blocking the
  client I/O loop. Completion uses the same per-POST deadline. Other unacknowledged
  notification failures remain logged. Synchronous transports acknowledge their
  send result and preserve returned errors.
- Dropping the last client or transport aborts pending HTTP acknowledgements.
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

- `cargo test --locked -p ocean-mcp --test http_session` runs the HTTP client
  against a fake server: sessions, version header, event stream, stopped calls,
  server questions, broken replies, redirects, logins, and slow, lost, refused
  and changed servers. `--test mcp_e2e` does the same
  for a server program (`fake_server`).
- `cargo test --locked -p ocean-mcp --test sign_in` signs in to a fake server with a
  fake sign-in server: what is asked of whom, forged and foreign answers, renewals,
  and that a login goes nowhere else. It opens no browser.
- `cargo test -p ocean-mcp --test web_search_connect` checks that disabled web search servers are skipped and cross-origin redirects are not followed.
- `cargo test --locked -p ocean-mcp client::tests` covers raw tool result preservation, request parameters, and expired deadlines using loopback HTTP.
- `cargo test -p ocean-mcp --test jsonrpc_wire` checks outgoing JSON, error formatting and response ID mismatches.
- `cargo test -p ocean-mcp project::` covers pre-cancelled and missing-command project launches.

- `cargo test --locked -p ocean-mcp`
- `cargo clippy --locked -p ocean-mcp --all-targets -- -D warnings`
- `cargo xtask docs-check`
- A read-only actual stdio invocation against the running daemon verifies live
  projections separately from fixture tests; it must not invoke write tools.

## Child devlog Index

- None.
