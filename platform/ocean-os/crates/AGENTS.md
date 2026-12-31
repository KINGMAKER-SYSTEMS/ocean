# crates/ — Canonical Rust Workspace Index

## Purpose

This child doc governs `crates/` and is the canonical ownership, entry-point, and validation index for every Ocean OS workspace package. Root/bootstrap docs point here instead of maintaining competing crate inventories.

## Ownership

- **Scope:** `crates/` plus the root `xtask` workspace package
- **Parent contract:** `../AGENTS.md` — read it first
- **Primary owner:** Rust workspace maintainers and agents editing crate source

## Local Contracts


- Treat each package as an ownership boundary.
- Read the target package's local `AGENTS.md` when the index links one.
- Do not introduce cross-crate coupling without documenting the contract in affected owner docs.
- `ocean-observatory::auth::windows_file` supplies protected current-user-only
  file primitives for daemon credentials, provider auth-file publication, the
  Surface proxy and Tauri Room consent. These callers share file custody only,
  not Observatory storage or runtime policy.
- When adding/removing/renaming a workspace package, update this index in the same change and verify it against `cargo metadata --no-deps --format-version=1`.
- Every package manifest must inherit the root non-publication contract with `publish.workspace = true` / `publish = { workspace = true }`, or set `publish = false` explicitly. `cargo xtask docs-check` rejects a workspace member that omits this safeguard.
- Keep entry points and narrow validation current; stale routing information is a correctness defect for agent work.
- Product turn caps and truthful round counts span SDK, Agent, Runtime and Daemon;
  verify `cargo test --locked -p ocean-daemon --test agent_turn_max_turns`.
- Agent turns are session/workspace scoped and do not carry a Track-0 `room_id`. Durable collaboration uses `RoomKey` and `/v1/rooms/persistent/*`; LiveKit token minting remains independent at `/v1/rooms/{room_id}/livekit-token`.
- Terminal failures cross ocean-agent (separate terminal cause and prompt
  stderr, body-free session classification), ocean-core (optional request
  error and last error event), and ocean-daemon (atomic request settlement).
  Ocean Protocol owns byte-idle detection, Ocean Runtime owns round replay,
  and Ocean Agent resolves the configured total ceiling (native CLI defaults
  to two hours and preserves reported usage on interrupted delegation). Verify with
  `cargo test --locked -p ocean-daemon --test terminal_provider_error`
  and `cargo test --locked -p ocean-runtime --test round_retry`.
- Operator steering joins the daemon's HTTP and outcome ledger with
  `ocean-agent`'s turn-scoped inbox registry. The inbox registration supplies
  the accepting turn ID. Follow the two owning devlogs for focused fixtures.
- `ocean-agent-sdk::shared_session` (OMP MP01) is the shared-session authority contract: ordered `view`/`control` grants, a disclosure policy whose default is read-only, a closed three-command guest allowlist (`prompt`, `steer`, `cancel`), and `Authority::evaluate` as the single gate a host applies to every guest frame (protocol, share, participant, grant, policy, exact live turn). A `GuestFrame` names a share and never a session; no wire value exists for tool approval, model change or any other host-only mutation. It owns no transport, relay, admission or route; see `docs/specs/2026-12-03-shared-session-authority-and-protocol-contracts.md`.
- `ocean-agent-sdk::turn_notes` defines what Ocean writes into a turn's user
  message before the prompt: the undone changes, what hooks say, the code that a
  task names, the `[workspace: ...]` line, the start of the block with skills and
  saved notes, and how to drop them all, together with the session goal, for a
  reader of saved messages.
  ocean-agent writes them; ocean-agent, ocean-runtime and ocean-tui read past
  them. Verify `cargo test --locked -p ocean-agent-sdk turn_notes`.
- `ocean-agent-sdk::execution_kernel` (OMP EX01) owns the bounded private
  Python/JavaScript wire and per-cell callback gate. The runtime owns callback
  dispatch, permissions and the originating tool catalog. The execution
  extension owns the worker. See the
  [protocol](../docs/specs/2026-12-03-execution-kernel-protocol.md) and run
  `cargo test --locked -p ocean-agent-sdk --test execution_kernel`.
- A turn whose SDK `AgentTurnRequest::agent` does not resolve is refused, never
  run without the agent. `require_named_agent` is an opt-in addition:
  daemon admission captures a resolved nonempty exact-name tool policy; Agent
  enforces that ceiling after all tool additions and across provider fallback.
  Existing callers omit false. It requires a supporting daemon (older servers
  can ignore unknown fields), and conveys no caller identity or member grant.
- Tool discovery consumes Agent's final permitted catalog. Runtime owns
  the per-run search snapshot, activation, and exact-round dispatch check.
  See [ocean-runtime's contract](ocean-runtime/AGENTS.md).
- The current desktop product client is `surface-tauri`; removed client
  identifiers and parallel desktop prompt families must not be restored.
- Daemon Room execution uses immutable persisted binding/generation admission,
  header-only operator mutation authority, scoped context and exact output/cancel
  gates. Agent memory callbacks revalidate before and after store-lock waits;
  ordinary sessions/providers retain their contracts. The admission stage does
  not lift production Rooms migration holds or activate deferred mutation/UI work.
- Persistent room transcript rows and their per-room `seq` are the only durable room-event log. Store participant-mutation adapters return their committed join/leave marker for post-commit daemon wake publication; do not add a parallel room-events table or treat the bounded wake channel as authority.
- Session messages and tasks are core; see the Work Guidance in `platform/ocean-os/AGENTS.md`. Roles, joins, retries, budgets and graphs are not.
- xAI speech and chat share the `xai` credential resolver. OpenAI Realtime
  voice uses `openai-realtime`, and future embedding providers require
  dedicated blocks plus a live typed consumer before picker exposure.
- The `ocean-call` server SDK path is rustls-only. Keep `livekit-api` on `rustls-tls-native-roots`; do not re-enable `reqwest/native-tls`, `hyper-tls`, or `openssl-sys` through feature unification.
- The Chromium browser backend is quarantined behind the default-off
  `legacy-chromium` feature chain (`ocean-browser` → `ocean-runtime` →
  `ocean-agent` → `ocean-daemon`) while it is replaced by the OceanWebKit
  browser host. Default builds compile no chromiumoxide; the 19 `browser_*`
  tools keep their exact schemas but return `browser_host_unavailable`, and
  `/v1/browser/screencast` + `/v1/browser/input` serve the frozen `no-browser`
  contract from `browser_stream_stub.rs`. Validate both modes:
  `cargo check --workspace` and, when touching the legacy feature,
  `cargo clippy -p ocean-daemon --features legacy-chromium -- -D warnings` locally.

## Workspace Package Index

The workspace currently contains 35 Rust packages.

| Package | Owns | Does not own | Primary entry | Local contract | Narrow validation |
|---|---|---|---|---|---|
| `ocean-acp` | ACP stdio bridge for Zed/editors | Runtime/session authority | `ocean-acp/src/main.rs`, `daemon.rs` | — | `cargo test -p ocean-acp` |
| `ocean-agent` | Sessions/history, durable admitted turn markers and startup reconciliation, prompt assembly, capability/runtime facade, project instruction trust, which skills a turn can use, trusted project MCP imports, trusted command catalog/expansion and opaque admitted Room memory/history/resource tools | Provider wire encoding; client UI; daemon admission and credentials | `ocean-agent/src/lib.rs`, `ocean-agent/src/session/mod.rs`, `ocean-agent/src/system_prompt.rs`, `ocean-agent/src/project_instruction.rs`, `ocean-agent/src/project_command.rs`, `ocean-agent/src/memory_tools.rs`, `ocean-agent/src/notes.rs`, `ocean-agent/src/room_history.rs`, `ocean-agent/src/room_resources.rs` | `ocean-agent/AGENTS.md` | `cargo test -p ocean-agent` |
| `ocean-agent-sdk` | Product session/turn/event/surface vocabulary (including revisioned session-config changes and provider-reported turn token footprints), Ocean Buddy vocabulary, project command metadata, explicit invocation intent and native-name reservations, strict duplicate-rejecting metadata-only `ocean.extension.service` v1 DTOs with bounded SemVer daemon identity, fixed parser diagnostics and NDJSON allocation/byte bounds, and shared-session authority wire types with a pure host-authoritative grant evaluator (OMP MP01) | Daemon execution, lifecycle adaptation, transport, and persistence | `ocean-agent-sdk/src/lib.rs`, `ocean-agent-sdk/src/buddy.rs`, `ocean-agent-sdk/src/extension_lifecycle.rs`, `ocean-agent-sdk/src/shared_session.rs` | — | `cargo test -p ocean-agent-sdk && cargo clippy -p ocean-agent-sdk --all-targets -- -D warnings` |
| `ocean-ast` | Tree-sitter structural selection, parse validation, what a source file defines and its outline | Filesystem edits and permissions | `ocean-ast/src/query.rs`, `definitions.rs`, `outline.rs` | — | `cargo test --locked -p ocean-runtime --lib tools::ast_edit::tests` |
| `ocean-board` | Card envelope codec and deterministic transcript projection | Room authority and rendering | `ocean-board/src/lib.rs` | `ocean-board/AGENTS.md` | `cargo test -p ocean-board` |
| `ocean-browser` | Legacy Chrome DevTools handle, launch, ordered non-internal tab filtering, `PrivateDir` RAII guard and `prepare_isolated_profile` private session directories (0700; recursive seed copy that skips runtime artifacts and special files), `launch_isolated` per-session Chrome that owns and removes its profile, the one owner of a started Chrome (`process.rs`: asks it to quit, kills its process group after two seconds, reaps it, then deletes the profile, without an async runtime), removal of what a killed Ocean left (`leftovers.rs`), attaching only to the Chrome a profile names, perception, whole-page readings (`reading.rs`, pure: parts, `from`, `find`) of the page and all its frames over a short raw DevTools connection that also places clicks by ref (`frames.rs`), key names and combinations (`keys.rs`), the files that chats download (`files.rs`: one folder per chat, seven days, moved there once complete; `downloads.rs`: their list), and network capture of all tabs with their text bodies over a DevTools connection of its own (`netcap.rs`) (feature-gated, default-off `legacy-chromium`; replaced by the OceanWebKit browser host) | Runtime permission policy and tool registration | `ocean-browser/src/lib.rs` | — | `cargo test -p ocean-browser --features legacy-chromium` (`tests/lifecycle.rs` runs `examples/fake_browser.rs` as Chrome; real Chrome: add `-- --ignored`) |
| `ocean-call` | PSTN/Twilio/LiveKit audio and call-intelligence pipeline | Daemon HTTP route ownership | `ocean-call/src/lib.rs`, `session_task.rs` | — | `cargo test -p ocean-call`; focused orchestrator wake/cooldown coverage: `cargo test -p ocean-call orchestrator::`; `cargo test -p ocean-call --test segment_state` for interim reset and silence buffering |
| `ocean-cli` | The commands of `ocean`, one file each: thin daemon command/prompt/session client, extension state reads and change requests, local subprocess plugin authoring, `restore`, `doctor`, `hooks`, `hub`, `mcp` (also `/mcp` in the terminal) and `notify`; the binary `ocean-rs` is a second name for them | Agent loop, session persistence, extension service lifecycle, extension registry files, how a copy is put back (ocean-store) | `ocean-cli/src/lib.rs`, `ocean-cli/src/commands/` | — | `cargo test -p ocean-cli` |
| `ocean-code` | The definitions of a Git repository, stored once per file content, and the pack of code that a task names | Which chats get a pack and its frame (`ocean-agent`); parsing (`ocean-ast`) | `ocean-code/src/lib.rs`, `index.rs`, `pack.rs` | — | `cargo test --locked -p ocean-code` |
| `ocean-context` | Evidence-bearing handoff claims, extraction, replay, reverification | Agent sessions; hashline edits; general AST summaries | `ocean-context/src/lib.rs`, `extract.rs` | — | `cargo test -p ocean-context` |
| `ocean-core` | Low-level daemon request/response/event/session protocol types; `clients.rs`: the one table of what every client name means; `speech.rs`: turns a written reply into one fit to be read aloud; `permission.rs`: what a screen shows of a call that waits for an answer; `extensions.rs`: what a screen says of an installed extension; `redact.rs`: hides keys and tokens in a text | Product-facing agent SDK behavior | `ocean-core/src/lib.rs`, `clients.rs`, `speech.rs`, `permission.rs`, `extensions.rs` | `ocean-core/AGENTS.md` | `cargo test -p ocean-core` |
| `ocean-daemon` | HTTP/SSE service, model catalog and picker projection, execution authority, messages and tasks between sessions, opt-in operator DAP snapshots, sole descriptor/reparse-safe four-file extension registry with strict publication-marker reads, local quarantine/mutations/journaled publication/recovery/retention/grant confirmation, operator-only loopback routes that install, trust, enable, disable, update and remove extensions, and common exact service-authority derivation, authoritative metadata-only extension lifecycle publication with mismatch-safe project identity and pre-admission terminal guards, checked project snapshot/epoch/reap reconciliation, cancellation-aware concurrent replay/ACK draining with bounded ACK state, boot-local replay/live delivery, strict native stdio supervision, heartbeat/restart/backoff/circuit policy with scope-stable history, bounded redacted stderr, descriptor/file-id-bound executable and assigned roots, minimal environment/secret bindings, generation-safe Unix cleanup with immediate bounded retry and retained process/temp-root authority, unsupported-platform status, bounded public GitHub projection, room/federation adapters, observatory auth, a copy of the data every 15 minutes | Provider implementation; client-owned state; extension mutation CLI, Git acquisition or durable lifecycle replay; GitHub authentication/writes/aggregation; room durability (owned by ocean-store); Observatory auth logic | `ocean-daemon/src/main.rs`, `session_messages.rs`, `debug_adapter.rs`, `extension_registry.rs`, `extension_registry/transaction.rs`, `extension_registry/mutation.rs`, `extension_service.rs`, `extension_lifecycle.rs`, `devices.rs` (connected devices), `github.rs`, `room_federation.rs`, `persistent_rooms.rs`, `calls.rs`, `copies.rs` | `ocean-daemon/AGENTS.md` | `cargo test -p ocean-daemon` (shared-store custody: `cargo test --locked -p ocean-daemon --test startup_bind`; soak faults: `cargo test -p ocean-daemon --test soak_faults`, see [`docs/RELIABILITY_SOAK.md`](../docs/RELIABILITY_SOAK.md)) |
| `ocean-dap` | Bounded stdio DAP framing, request correlation, deadlines, and separate output capture | Adapter selection, authorization, subprocess ownership, and HTTP | `ocean-dap/src/lib.rs` | `ocean-dap/AGENTS.md` | `cargo test --locked -p ocean-dap --lib` |
| `ocean-extension` | Schema-v1 extension package parsing, filesystem-independent metadata validation, SemVer compatibility, and confined resource validation | Install/trust/enable state; routes; execution | `ocean-extension/src/lib.rs` | `ocean-extension/AGENTS.md` | `cargo test -p ocean-extension` |
| `ocean-hands` | Computer control that nothing registers yet: the command lines a model writes (`click 10 20`, `press cmd+t`), their safety rules, a runner on a fake screen and four agent tools; mostly copied from Freefall | A real screen, mouse or keyboard, permission prompts, model calls | `ocean-hands/src/tools.rs::HandsProvider`, `core/run.rs` | `ocean-hands/AGENTS.md` | `cargo test --locked -p ocean-hands` |
| `ocean-hashline` | File-hash-anchored surgical edits, byte-bounded snapshots (64 MiB text per store) and stale recovery with non-evicting transient preflight forks | General AST summarization or session persistence | `ocean-hashline/src/lib.rs`, `patcher.rs`, `snapshot.rs` | — | `cargo test -p ocean-hashline` and `cargo clippy --locked -p ocean-hashline --lib -- -D warnings` |
| `ocean-heartbeat` | Scheduled/routine CLI that requests session-scoped replay when waiting for wake completion and preflights explicit wake models against the daemon catalog (a model at a provider's limit passes, since the turn can go on elsewhere); wake ACK deadline defaults to 300 seconds and accepts a positive OCEAN_HEARTBEAT_TIMEOUT_SECS override | In-daemon scheduling authority | `ocean-heartbeat/src/main.rs` | — | `cargo test -p ocean-heartbeat` |
| `ocean-hooks` | Plugin-agnostic subprocess lifecycle hooks: events, the settings and filters of an entry, payloads and answers in the words of Claude Code, and one runner (`ocean-spawn` session, one deadline for stdin, output and exit, basic environment except for `Stop`). Every folder, that of the chat and those of `projects`, is asked about with `ocean_spawn::folder::look_in_time`, and the program starts with `start_on_a_thread`: both can hang on a disk that does not answer | When an event happens and what follows from an answer (ocean-agent); plugin/MCP tool protocols | `ocean-hooks/src/lib.rs`, `payload.rs`, `answer.rs`, `matching.rs`, `process.rs`, `record.rs` | — | `cargo test -p ocean-hooks` |
| `ocean-longhouse` | Correlation-aware sequential evidence, pure review planning, legacy net-weight quorum, council/convene (explicit nonempty model selection; no provider defaults), titles, escrow, recall/revocation | Daemon execution authority; messages and tasks between sessions | `ocean-longhouse/src/lib.rs`, `evidence.rs`, `quorum.rs`, `planner.rs`, `convene.rs`, `escrow.rs` | — | `cargo test -p ocean-longhouse --lib evidence` for evidence helpers, leader ties and reviewer accessors, answer normalization and council tests via `cargo test -p ocean-longhouse convene::`, tuning table formatting via `cargo test --locked -p ocean-longhouse --bin lh-tune` |
| `ocean-lsp` | Language-server clients with drop/reload cleanup, which servers run and for how long, discovery, diagnostics ledger, `lsp` tool, what a server changes in the project, the note on errors that a turn's changes brought | General AST parsing or editor UI | `ocean-lsp/src/lib.rs`, `tool.rs`, `workspace_edit.rs`, `running.rs`, `new_errors.rs` | `ocean-lsp/AGENTS.md` | `cargo test -p ocean-lsp` |
| `ocean-mcp` | External MCP client adapters, logins of tool servers and local-daemon stdio server | Daemon execution/identity authority; subprocess plugins | `ocean-mcp/src/lib.rs`, `servers.rs`, `ocean-mcp/src/bin/ocean_mcp.rs` | `ocean-mcp/AGENTS.md` | `cargo test -p ocean-mcp` |
| `ocean-memory` | Typed provenance-bearing SQLite operator/project/Room memory, which notes a chat can use and the search in them, what jobs learned until their work is merged, scoped fact lifecycle, reversible offline rollback | Session transcripts; shared Bedrock storage; daemon admission | `ocean-memory/src/lib.rs`, `ocean-memory/src/notes.rs`, `ocean-memory/src/lifecycle.rs`, `ocean-memory/src/bin/ocean-memory-rollback.rs` | `ocean-memory/AGENTS.md` | `cargo test -p ocean-memory` |
| `ocean-minimizer` | Standalone conservative output minimization for already-tokenized cargo/git/gh/npm/npx/pytest invocations (consumed by `ocean-runtime` under Minimizer M2c) | Shell parsing/execution; TOML/config; artifacts; profile policy | `ocean-minimizer/src/lib.rs::minimize` | `ocean-minimizer/AGENTS.md` | `cargo test -p ocean-minimizer && cargo clippy -p ocean-minimizer --all-targets -- -D warnings` |
| `ocean-oauth` | Browser OAuth/PKCE login and Ocean auth-file writes | Model routing and provider wire calls | `ocean-oauth/src/lib.rs` | `ocean-oauth/AGENTS.md` | `cargo test -p ocean-oauth` |
| `ocean-observatory` | Metadata-only event schema, structural redaction allow-list, cursor semantics, SQLite/WAL persistence, scoped observer auth (HMAC-SHA256), boot-bound mode-0600 token-file distribution, extension admission validation (cycle/depth/cross-authority/idempotency), and in-memory single-use binding tokens | Daemon event adapters or Surface rendering | `ocean-observatory/src/lib.rs`, `ocean-observatory/src/auth.rs`, `ocean-observatory/src/admission.rs` | — | `cargo test -p ocean-observatory` |
| `ocean-plugin` | Subprocess plugin manifests, lifecycle, JSON-RPC, capability adapter | External MCP transport | `ocean-plugin/src/subprocess.rs`, `plugin.rs` | [README](ocean-plugin/README.md) | `cargo test --locked -p ocean-plugin --test plugin_e2e` |
| `ocean-protocol` | Anthropic/OpenAI/Gemini/Codex wire encoding, streaming, retry, login hub transport, the wire model of a route and Unix Grok/Cursor/Antigravity CLI delegation | Model catalog, credentials, readiness | `ocean-protocol/src/lib.rs`, `providers/`, `local_context.rs` (local model metadata), `model_list.rs` (what a provider lists about a model) | `ocean-protocol/AGENTS.md` | `cargo test -p ocean-protocol` |
| `ocean-providers` | Model catalog/routing, the one table of model facts, route tiers, credentials, aliases, login hub health, readiness (including native Grok/Cursor/Antigravity status, Antigravity model discovery and qualified xAI API routes), shared state/auth directory selection, the one persisted memory of refused and working logins, borrowed Claude CLI file renewal snapshots and auth-file write custody | Provider request/stream encoding | `ocean-providers/src/lib.rs`, `ocean-providers/src/models.rs`, `ocean-providers/src/auth_file.rs`, `ocean-providers/src/health.rs` | `ocean-providers/AGENTS.md` | `cargo test -p ocean-providers` |
| `ocean-runtime` | Agent loop, permission gates, cancellation, capability/tool execution, the text of PDFs, notebooks and zip files, provider context checkpoint/rewind, the undo record of what tool calls change in a project and taking turns back, idle-session LRU state eviction, runtime events | Session persistence; model credential routing | `ocean-runtime/src/lib.rs`, `agent_loop.rs`, `context_checkpoint.rs` | `ocean-runtime/AGENTS.md` | `cargo test -p ocean-runtime` |
| `ocean-search` | Bounded typed in-memory and trusted-root filesystem byte search over `ocean-walker`, the optional engine behind runtime grep | The `grep` tool, path authorization, capability/profile/tool wiring | `ocean-search/src/lib.rs::search_bytes`, `search_path`, `visit_path_matches` | `ocean-search/AGENTS.md` | `cargo test -p ocean-search && cargo clippy -p ocean-search --all-targets -- -D warnings` |
| `ocean-skills` | Which skills there are, kept in memory (`library.rs`), the deterministic exact-token and inspectable choice of those that fit a prompt (`prepare.rs`), what a message says of them (`hints.rs`), opening a skill's files without following links (`files.rs`), workflow briefs | Whose skills count for a turn, and `skill://` in `read` (`ocean-agent/src/skills.rs`); routes (ocean-daemon) | `ocean-skills/src/lib.rs`, `library.rs`, `prepare.rs` | — | `cargo test --locked -p ocean-skills` |
| `ocean-spawn` | Starting programs in a Unix session of their own, stopping them with everything they started, killing them all for a process that ends early, the lower priority of what a model starts inside `giving_way`, starting the one program of Ocean's that outlives it, and the wall around what a model starts inside `walls::behind`: `sandbox-exec` on macOS, `bwrap` on Linux. `folder` is the one way to ask about a folder that a person, a chat or a room names, to read in it and to start a program there: with a limit, on a thread that may be lost, and it knows what hangs. Of Ocean's crates it uses only ocean-core, so that the others can use it | Which work has a wall (ocean-agent) and what it recorded (ocean-daemon), reading its output, permission | `ocean-spawn/src/lib.rs`, `folder.rs`, `walls.rs` | — | `cargo test --locked -p ocean-spawn`; `tests/starts.rs` lists the files that still start programs by themselves, and that list may only get shorter. `tests/walls_attacks.rs` holds the attacks that a wall has to stop; they run only on GitHub's machines, so a change of a rule needs the complete check. A new rule needs an attack that does harm without it |
| `ocean-store` | SQLite session messages; durable rooms/rosters/transcripts and initial team-service origin; access/outbox, normalized federation mentions and durable mention turn limits; local owner roles and generation-bound agent decisions; attachment metadata, profiles, resource grants/audits and participant retirement; where Ocean's data is and what takes up its space, copies of all of it, their second disk and their restore | Agent sessions, memory, Longhouse titles; federation network client; when to copy (daemon) | `ocean-store/src/lib.rs`, `session_messages.rs`, `places.rs`, `snapshot.rs`, `storage.rs`, `room_cards.rs`, `room_connection.rs`, `room_profile.rs`, `room_resources.rs`, `room_retirement.rs` | `ocean-store/AGENTS.md` | `cargo test -p ocean-store` |
| `ocean-tui` | The program `ocean`: the commands of `ocean-cli`, and without one the Ratatui steering cockpit, client interaction, session-scoped permission handling on global SSE, and permission recovery after SSE gaps | Agent/session/runtime authority | `ocean-tui/src/main.rs`, `shell/` | `ocean-tui/AGENTS.md` | `cargo test -p ocean-tui` (focused: `cargo test --locked -p ocean-tui --bin ocean-tui global_permission` or `cargo test --locked -p ocean-tui --bin ocean-tui git_status`; health/autostart: `cargo test --locked -p ocean-tui --bin ocean-tui shell::daemon_boot::tests`) |
| `ocean-walker` | Native filesystem traversal, filtering, parallel candidate delivery, and TTL scan caching | Typed content search; the runtime grep/glob tools or capability wiring | `ocean-walker/src/lib.rs::WalkRequest`, `walk_entries`, `collect_entries` | `ocean-walker/AGENTS.md` | `cargo test -p ocean-walker && cargo clippy -p ocean-walker --all-targets -- -D warnings` |
| `xtask` | Repository docs/index checks, the limits of file sizes, canonical repository/compatibility/MSRV gate manifests, WebRTC-cache recovery, the list of code that no program reaches | Production runtime behavior | `../xtask/src/main.rs` | `../xtask/README.md` | `cargo test -p xtask && cargo xtask docs-check && cargo xtask ci --compatibility` |

## Non-default Members

- `ocean-ast` is built transitively through `ocean-runtime` for structural queries and edit previews. Run its unit tests explicitly with `cargo test -p ocean-ast` (extension/language tables in `lang`, query targets and syntax validation in `query`, definitions in `definitions`, outlines in `outline`). The hashes of saved handoff claims come from `shapes`, so a shape must never change for the same Rust or TypeScript source; `cargo test --locked -p ocean-context saved_hashes` holds examples. The walk keeps its place on the heap: source nests as deep as a file is long, and a stack that overflows ends the daemon.
- `ocean-code` is built through `ocean-agent`, for `src/starting_pack.rs` and the program `ocean-code-replay`. An index is `<folder>/<hash of the shared Git folder>.db`, readable by its owner only, and is derived: raise `VERSION` in `index.rs` when a column or the definitions change, and it is built again. Its rows belong to a Git blob id, so worktrees share them and none is ever out of date; what a worktree changed on disk is parsed in memory. Only files that Git tracks may appear, and none that `ocean_core::private_files` names. A pack holds at most about 10,000 tokens. Every line in it begins with a number, a dash or a word of Ocean, such as `File` before a path: a path is text of the repository too, and none may pass for a note of Ocean. `Task::until` limits only the two Git searches, for tests and for what changes together: the names and their code come from the index and are always there, however late the list of the worktree is. A turn waits for that list, so ask nothing once for each file; for 50,000 files it takes about 0.15 seconds. Take what changed from `ls-files -m`, which compares contents: `diff-files` also names every file that was only copied or touched, and each would be parsed for every chat. Never let a search in a worktree look at a commit; that is many times slower than the files on disk.
- `ocean-code-replay --sessions <folder> --repo <checkout> --index <folder>` (in `ocean-agent`) builds the pack of each saved factory job at the commit where the job started and counts how often it holds a file that the job changed. The setting `[code] starting_pack` stays off below 60%. Jobs that only made new files are counted apart, because no pack can hold those. The searches have as long as in a turn (`PACK_TIME_LIMIT`), and it prints how long each part took. It only reads sessions and repositories, and prints counts: no name, path or word of a task, not even in an error. Test it on made-up jobs with `cargo test --locked -p ocean-agent --test code_replay`.
- `ocean-agent` assembles opt-in `web_search`, `ocean-mcp` owns the Brave MCP
  adapter, and `ocean-runtime` owns source citations. The registered-tool
  fixture is `cargo test --locked -p ocean-agent --lib tests::web_search::`.
- `ocean-board` is a pure transcript projector. Store, daemon and TUI already compile it as a dependency, so it has no separate default-member entry. Validate its wire fixtures with `cargo test -p ocean-board`.
- `ocean-minimizer` is a standalone, dependency-free library built transitively through `ocean-runtime` for Minimizer M2 (`HarnessProfile::Factory`, `Cli`, and `Tui` wire `command_output_minimization` through `PromptControl` → `SessionContext`, with operator kill-switch `OCEAN_COMMAND_MINIMIZATION=0`/`false`/`off`). Its direct unit/fixture test suite stays outside `default-members` like `ocean-ast`; validate it explicitly with `cargo test -p ocean-minimizer` or through `--workspace`.
- `ocean-walker` is built transitively through `ocean-search`, its only user. Its own test suite stays outside `default-members` like `ocean-ast`; run it with `cargo test -p ocean-walker` or through `--workspace`.
- `ocean-search` is built transitively through `ocean-runtime` for the `native` engine of `grep`. Runtime grep may use this crate behind OCEAN_SEARCH_ENGINE. It must be no less strict than the grep it replaces. Path authorization for all file tools is separate work. Its own test suite stays outside `default-members` like `ocean-ast`; run it with `cargo test -p ocean-search` or through `--workspace`, and the comparison with `cargo test -p ocean-runtime --test search_parity`.
- `ocean-hands` holds computer-control parts that nothing in Ocean calls yet, so it stays outside `default-members`. Validate it with `cargo test --locked -p ocean-hands`.
- `xtask` is a developer task runner, not a product binary. Invoke it explicitly with `cargo xtask <command>`; `cargo xtask ci` owns the optional broad local verification manifest while workspace commands still build/test xtask through `--workspace`. Automatic monorepo CI is owned by root `.github/`; it tests every workspace member, so a new package needs no entry there.

## Cross-crate Change Impact

| Change | Read/coordinate first | Required fanout |
|---|---|---|
| Shared request/session serde | defining owner in `ocean-core` or `ocean-agent-sdk`, plus `ocean-agent`, daemon, TUI/ACP consumers | Owner tests + `cargo check --workspace --tests` |
| Runtime `AgentEvent` / product turn-event bridge | `ocean-runtime`, `ocean-agent`, `ocean-agent-sdk`, daemon, TUI/ACP consumers | Runtime/SDK/agent tests + `cargo check --workspace --tests` |
| Agent session persistence/rebind | `ocean-agent`, daemon | `cargo test -p ocean-agent`; daemon tests; workspace gate |
| Tool execution/permissions/cwd/cancellation | runtime, agent, daemon | Runtime E2E/permission tests; daemon tests; workspace gate |
| Model catalog/routing | providers, protocol, agent, TUI | `cargo test -p ocean-providers`; protocol tests; workspace tests |
| Provider wire/streaming | protocol provider module | Focused fixtures + `cargo test -p ocean-protocol` |
| HTTP/SSE route | daemon plus core/SDK consumers | Narrow route tests + daemon tests + client compile/tests |
| TUI shared enum/render/event flow | TUI plus event owner | TUI tests/release build; workspace tests for shared enums |
| Persistence schema | owning store/memory/context/Longhouse package | Migration/backward-compat and restart-persistence tests |


## Work Guidance

- `ocean-runtime/src/tools/glob_tool.rs` owns glob lexical output: preserve
  interior literal-prefix dots, omit leading `./` in unbound relative wildcard
  results, omit interior dots after wildcards, and never canonicalize symlinks
  or resolve parents for normalization. This is not exact
  legacy output parity; see `ocean-runtime/AGENTS.md` and validate with
  `cargo test --locked -p ocean-runtime --lib tools::glob_tool::tests`.

- `ocean-runtime` owns lossless session artifact byte insertion/recovery and
  exact-byte resolver adaptation (`src/artifacts.rs`, `tools/artifact_resource.rs`).
  Its devlog lists narrow storage, read, session-pressure and spill-wiring tests;
  text minimizer pins retain their existing budgets/publication boundary.

- `ocean-runtime/src/tools/web_fetch.rs` owns bounded fetch transport policies,
  decoded-body capture status, rendered-text byte windows and complete exact-body
  session artifact recovery. `capability.rs` binds the same enabled session store
  used by registered `read`. Registered checks cover restart/binary byte recovery,
  disabled/unbound/unavailable stores, relative redirects, the ten/eleven-hop
  boundary and readback after listener closure. See the runtime contract and
  `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests` /
  `cargo test --locked -p ocean-runtime --test artifact_spill_wiring web_fetch_ -- --test-threads=1`.

- Plugin stdio payloads are capped at 16 MiB by bounded reads and defensive checks before extracting buffered or EOF-delimited frames. The LF delimiter is excluded from the byte cap. Validate with `cargo test --locked -p ocean-plugin`.

- `ocean-cli` normalizes the daemon base URL once before command dispatch; all daemon requests, including those of `ocean prompt`, use that base. `cargo test -p ocean-cli` covers real CLI requests with flag/environment URLs and zero, one, or multiple trailing slashes.
- `ocean-cli/src/once.rs` sends a turn so that it runs once, and waits for its end
  across a restart of the daemon. `ocean prompt` and the terminal use it, and another
  Rust program that starts turns should as well. When its pauses or its idea of a
  final answer change, change them in the web app, the courier hub and `oceanmesh`
  too; `../docs/OCEAN_ECOSYSTEM_CONTRACT.md` has the rules. Verify with
  `cargo test --locked -p ocean-cli --test lost_answers` and, against a real daemon,
  `cargo test --locked -p ocean-daemon --test soak_faults message_id`.
- `ocean prompt` stops its turn when a signal ends it, but a signal that it was started
  to ignore, as with `nohup`, stays ignored. A turn that a restart resumed gets its
  approvals denied; with `--yolo` the command then exits with 1.
- `ocean prompt` asks at the terminal about a call that needs a person, with
  every detail, whatever `--permission-mode allow` or `--yolo` say. Without a
  terminal it denies the call at once. A call that the daemon settles by itself
  takes its question back, and what was typed for it does not answer the next one.
  Verify with `cargo test --locked -p ocean-cli --test person_approval`.
- `ocean restore` and `ocean doctor` work without a daemon. `doctor` only reads, and
  `doctor walls` shows the file that the daemon's `walls.rs` writes. No
  finding may show a secret: `auth.json` gives names, `ocean.toml` gives what
  `Settings` says about it, and a job gives the paths of its programs. Verify with
  `cargo test --locked -p ocean-cli --test data` and `doctor`.
- `ocean hooks` changes `ocean.toml` through `ocean_agent::settings_file` and
  works without a daemon. `ocean notify` passes the title of a chat to
  `osascript` or `notify-send` as an argument after `--`, never as a script or
  an option. Tests put a stand-in for that program first on the `PATH`. `test` runs the
  hook in the CLI itself, with a payload of `hook_sample.rs`, so no route can start one.
  A new event needs a sample there. Verify with
  `cargo test --locked -p ocean-cli --test tell_me --test hooks`.
- `ocean hub key` makes, lists and removes the keys of a login hub in
  `hub-keys.json`, without a daemon. Verify with
  `cargo test --locked -p ocean-cli --test hub`.
- `ocean mcp` changes the `[[mcp.server]]` entries itself, also without a daemon,
  and has the daemon connect, test, sign in and sign out. The owner's key goes only
  to a daemon on this machine (`owner.rs`). It never takes or shows the value of a
  variable or header, and `import` skips those in the settings of Claude Code while
  it parses them. The terminal runs the same code. Verify with
  `cargo test --locked -p ocean-cli --test mcp`; its servers and daemon are stubs.
- `ocean-rs extension list`, `inspect`, `doctor` and `status` only send GET
  requests to the daemon and print its JSON. `extension.rs` retries a list that
  answers 503 `extension_state_busy`, up to five requests in all. Verify with
  `cargo test --locked -p ocean-cli --test extension_state`.
- `extension/change.rs` owns `install`, `trust`, `enable`, `disable`, `update` and
  `remove`. It reads the revision from the list, then sends the change once and never
  again, whatever comes back. The operator key goes only to a loopback address, past
  proxies and redirects. Stdout holds only the daemon's JSON. An answer counts only
  if its parts and its HTTP status agree; exit codes are 0, 1, 3, 4 and 5 as in the
  [A3b contract](../docs/specs/2026-10-03-ocean-extension-a3b-contract-amendment.md),
  and 5 whenever a fact is unproven. Verify with
  `cargo test --locked -p ocean-cli --test extension_change` and, against a real
  daemon, `cargo test --locked -p ocean-daemon --test extension_startup`.
- `ocean-rs extension init` writes a fresh subprocess tool project and `validate`
  statically checks its `plugin.toml` and entry. The author builds separately.
  Unit tests for both live in `commands/extension/author.rs`:
  `cargo test -p ocean-cli extension::author`. The integration target
  `cargo test --locked -p ocean-cli --test extension_author` builds the generated
  plugin and verifies stdio, namespacing, and the runtime adapter's permission
  flag. See [plugin authoring](../docs/PLUGINS.md#scaffold-a-local-tool-plugin).
- `ocean-heartbeat` subscribes with `replay=1` after admission so fast terminal events are not lost; it still filters replayed history by turn id and ignores running statuses. Its unit tests pin character-counted model suggestions, home expansion, config round trips, and use a local HTTP fixture to verify completed/failed wake exit codes without provider access. Generated launchd plists XML-escape every interpolated string value.
- Prefer small, explicit package boundaries.
- Hashline overlap validation runs when each pending operation is flushed and reports the offending hunk source line. Insertions remain exempt. Validate with `cargo test --locked -p ocean-hashline`.
- Handoff store helper tests cover fence sizing, claims-block parsing, safe file names, the newest handoff of a folder, and the default `<repo_root>/.ocean/handoffs` location contract. A handoff quotes the user, so a folder that `write_handoff` creates ignores itself in Git; an existing one is left as it is. Verify with `cargo test -p ocean-context store`.
- Hashline header and range scanner tests cover tag syntax, separators, and the inclusive span limit. Validate with `cargo test -p ocean-hashline tokenizer::tests`.
- Hashline stale-edit recovery helper tests cover exact matching, anchor shifts, line remapping, and the two recovery strategies called directly (`apply_to_snapshot` transplant plus no-op/absent-context/ambiguous refusals, `replay_session_chain` replay plus line-count/row/EOF gates). Validate with `cargo test -p ocean-hashline recovery::`.
- Hashline patcher tests cover phantom lines, boundary insertions, edit ordering, and `apply_ops` EOF bound rejection before lowering (plus its happy path). Validate with `cargo test -p ocean-hashline patcher::tests`.
- Run the narrowest relevant package check first, then the targeted root checks for the actual change.
- Longhouse turn preparation and inspection require a strict majority of non-stopword name words (at least two characters, parenthesized aliases excluded) plus a scored name hit. Description hits only order eligible candidates; explicit role/objective assembly uses `SkillIndex::rank_for_role`, which retains description ranking and returns no workflows. Verify with `cargo test --locked -p ocean-skills`; `relevance_v2.json` pins exact skill/workflow scores and terms.
- Longhouse quorum trajectory accessor coverage, including latest-wins captured stances, runs with `cargo test -p ocean-longhouse quorum::`.
- Session/history changes usually cross `ocean-agent`, `ocean-core`, and `ocean-daemon`; coordinate explicitly.
- ACP conversion tests in `ocean-acp/src/convert.rs` pin Markdown table escaping, cell formatting, and fenced JSON output. Run `cargo test -p ocean-acp convert`.
- ACP daemon HTTP client fixtures live in `ocean-acp/src/daemon.rs`: loopback-only tests cover base URL normalization, optional session query filters, session creation, model selection, cancellation/rejections, and that a turn request carries a `message_id` which a resubmit of the same prompt repeats. Validate with `cargo test -p ocean-acp`.
- ACP editor modes prefer additive `/v1/models.routes` and `current.route`, preserving qualified auth ids as session-local per-turn overrides. Optional mode `_meta.ocean.ready` and `effort_levels` preserve daemon capability metadata for editor controls; never infer entitlement from readiness. Legacy daemons retain bare-id choices. Omit explicitly disconnected alternatives because ACP modes have no disabled field; retain the current route even when disconnected or retired. Validate with `cargo test -p ocean-acp`.
- A mode chosen in the editor goes along with every turn. For a chat that stays on its owner's own computers it is also saved with `PATCH .../config` before the next turn, because only that lets the chat leave and the daemon refuses it while a turn runs. Validate with `cargo test -p ocean-acp --test editor_permissions`.
- `/jobs` in an editor is answered by the daemon without a turn (`ocean-acp/src/jobs.rs`). The bridge offers it with `available_commands_update` right after it has answered `session/new` or `session/load`. Verify with `cargo test --locked -p ocean-acp jobs` and `--test editor_permissions`.
- An ACP permission question carries the whole call (`ocean_core::permission_card`) and, when it needs a person, `_meta.ocean.person_required: true`; the editor must not answer that one from a setting. `AllowAlways` is offered only with `can_always_allow`, under a name that says which tool it covers. The bridge reads the control stream while questions are open, so a call that the daemon settles closes its question in the editor. Validate with `cargo test -p ocean-acp the_editor` and, over stdio against a stub daemon, `cargo test -p ocean-acp --test editor_permissions`.
- Public picker auth choices are owned by `ocean-providers::model_routes`; qualified selection ids preserve provider identity through runtime resolution and persisted session pins. Legacy wire-id catalog entries are owned by `ocean-providers::known_models`; every advertised id must round-trip through `resolve_model_selection`; older pinned routes remain valid even when absent from the picker. Models, their names, limits, thinking levels, picture and cache support and prices are listed only in [`ocean-providers`](ocean-providers/AGENTS.md); `ocean-protocol` depends on that crate for them, never the other way round. The dynamic-tool wire of the Kimi K3 series belongs to `ocean-protocol`, while bounded search/dispatch enforcement belongs to `ocean-runtime`.
- Hosted model labels are shared across auth routes. The daemon picker and
  TUI credential rows distinguish providers with short headings. Preserve
  provider-qualified IDs when grouping equal labels.
- Model readiness uses the provider health table after daemon catalog merging.
- The [Kimi Code catalog](ocean-providers/AGENTS.md) defaults to K3.1 Pro
  and keeps retiring K3 ids routable for pinned subscription sessions.
- Local model discovery, serving state, and Ollama digests belong to
  `ocean-daemon/src/local_model_discovery.rs`; `ocean-providers` owns the
  resulting picker labels, advertised ids, and alias selection checks.

## Verification

- `cargo test -p ocean-longhouse config::` covers mode parsing, default and per-mode enablement, timeout conversion, and optional URL handling without environment access.
- `cargo test -p ocean-agent-sdk --test ids_and_scoping` covers context usage floors, UUID conversions and display, and Longhouse session scope.

- Index parity: compare this table with `cargo metadata --no-deps --format-version=1`.
- Package logic: run the row's narrow command and the nearest local contract checks.
- Repo-wide completion: follow `../AGENTS.md`, including compatibility and MSRV lanes when build/dependency contracts change.

## Child devlog Index

- `ocean-board/` — room transcript card projection → `ocean-board/AGENTS.md`
- `ocean-agent/` — session/history, alias-safe startup reconciliation, system prompt loading, per-turn serving model, route and host, native CLI fallback compatibility, local provider login rotation, and folder-agent instructions and fallback policy → `ocean-agent/AGENTS.md`
- `ocean-core/` — shared protocol types → `ocean-core/AGENTS.md`
- `ocean-daemon/` — HTTP daemon, call session task wiring (`src/calls.rs`), process-lifetime session custody, API surface, local-model picker state/endpoint projection, guarded restart continuation, named-agent instruction delivery, persistent Rooms and owner-granted AgentsWorld floor levers → `ocean-daemon/AGENTS.md`
- `ocean-dap/` — bounded debug adapter transport → `ocean-dap/AGENTS.md`
- `ocean-extension/` — non-executing extension package schema validation → `ocean-extension/AGENTS.md`
- `ocean-hands/` — computer-control lines, safety rules, runner, tools and an optional Linux screen, not wired in yet → `ocean-hands/AGENTS.md`
- `ocean-lsp/` — code intelligence over workspace language servers → `ocean-lsp/AGENTS.md`
- `ocean-mcp/` — MCP clients and daemon-backed stdio server → `ocean-mcp/AGENTS.md`
- `ocean-memory/` — operator/project/Room memory, scoped lifecycle and offline rollback → `ocean-memory/AGENTS.md`
- `ocean-minimizer/` — standalone conservative command-output minimization → `ocean-minimizer/AGENTS.md`
- `ocean-oauth/` — browser OAuth + PKCE provider login → `ocean-oauth/AGENTS.md`
- `ocean-protocol/` — multi-provider LLM wire protocol → `ocean-protocol/AGENTS.md`
- `ocean-providers/` — model/credential routing and shared auth-file write custody → `ocean-providers/AGENTS.md`
- `ocean-runtime/` — agent loop and permission-gated tool execution → `ocean-runtime/AGENTS.md`
- `ocean-search/` — bounded typed byte/path search → `ocean-search/AGENTS.md`
- `ocean-store/` — SQLite durable Rooms, federation, authority decisions, attachments, profiles/resources and retirement, and the copies of Ocean's data → `ocean-store/AGENTS.md`
- `ocean-tui/` — terminal steering cockpit, local-model picker, download and preload, and installed-update notice → `ocean-tui/AGENTS.md`
- `ocean-walker/` — native filesystem traversal and scan caching → `ocean-walker/AGENTS.md`

- Skills cross three packages: `ocean-skills` finds, ranks and reads them;
  `ocean-agent/src/skills.rs` says which folders count for a turn, tells the agent
  and answers `skill://`; `ocean-daemon` keeps the list fresh and serves the
  routes. Verify: `cargo test --locked -p ocean-skills` and
  `cargo test --locked -p ocean-agent --lib skills`.

- PluginTool wire shape: `ocean-plugin`'s `PluginTool` serializes `input_schema` as the
  camel-case `inputSchema` key of the JSON-RPC `tools/list` payload and deserializes an
  absent `inputSchema` to `Value::Null` (serde's `Default` for `Value`); the documented
  `{}` empty-object schema is applied at the manifest seam by `ToolDecl::into_plugin_tool`.
  Verify: `cargo test --locked -p ocean-plugin --lib manifest::` and
  `cargo test --locked -p ocean-plugin --lib plugin::tests`.
