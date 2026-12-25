# ocean-lsp — Code Intelligence

## Purpose

This crate owns the `lsp` agent tool: one action-dispatched tool (status,
diagnostics, definition, references, hover, symbols, rename, rename_file, fixes,
apply, reload) backed by
the workspace's own language servers, registered through the same
`CapabilityProvider` seam as MCP.

## Ownership

- **Scope:** `crates/ocean-lsp/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** LSP client lifecycle, server auto-discovery, which servers run, the `lsp` tool surface, diagnostics dedupe, the note on new errors

## Local Contracts

- Dependency direction: `ocean-lsp` depends UP into `ocean-runtime`; `ocean-runtime` must never depend back on this crate.
- A server auto-enables only when BOTH its root marker is present in the workspace AND its binary is on `$PATH` (`servers.rs`). Adding a language is a new `ServerDef` entry — never a code change elsewhere (mechanism over integration long-tail).
- Clients are shared process-wide per `(server, workspace-root)` — never spawn one language server per session. `running.rs` owns them: two at once for all projects, closed after ten minutes without work, never while somebody holds the `Arc`. A server that ended by itself or did not start gets three more tries within ten minutes. One that Ocean closed does not count.
- `permission_for` in `tool.rs` says what a call needs a yes for: `lsp start <servers>`, `lsp rename`, `lsp rename_file`, `lsp apply`, a start and one of these in one, or `lsp reload`. `ocean-core/src/permission_card.rs` puts each into words. A call starts a server only if its own question said so. So one that ends between the question and the call is not started without a yes; the next call asks. A test that calls `execute` by itself has to call `permission_for` before.
- `writes_files_for` is true only for a rename with `apply:true` and for `apply`. The undo record of other chats waits for calls that write, and a question can take minutes.
- Say what is not known: a project that is still loading, a report that does not exist or is older than the text, a server that did not answer or was not asked.
- `new_errors.rs` is the round listener that tells the errors which a turn's changes brought, and only from a running, settled server; it never starts one. What a server says is text of the project: one line each, cut, and introduced as such.
- `tests/servers.rs` covers these four with `fake_lsp`.
- `LspClient` owns shared lifecycle control for the child and I/O tasks. Client drop, terminal reader/writer completion, and shutdown cancellation kill the child with everything that it started (`ocean_spawn::Group`), hand reaping to Tokio, abort tasks and settle pending requests; retained handles reject requests once stopped. Task lifecycle references and reader replies are weak; late task registration after stop aborts immediately. Reload removes clients under the registry lock, then guards the entire removed batch before bounded `shutdown`/`exit` outside it, so cancellation also stops unvisited retained clients. Lifecycle regressions live in `tests/lsp_e2e.rs`; reaping assertions require a running Tokio runtime.
- Positions are addressed by `file + line + symbol substring`, never by character column; an unmatched symbol is an ERROR ("re-read the file"), never a guess. Look a symbol up (`Symbol::position`) only when the server is ready, in the text that it was sent, and again for each try: a start can take a minute, and others write meanwhile.
- A fresh server must be settled via `wait_quiescent` before its first real query — rust-analyzer answers `null` mid-indexing. Trust the latest `experimental/serverStatus quiescent` when offered; otherwise require the `$/progress` active count to hold at zero for the settle window.
- Server→client requests MUST be answered (`workspace/configuration` gets one null per asked item) — rust-analyzer stalls its startup pipeline on an unanswered `window/workDoneProgress/create`.
- File URIs use `url::Url` filesystem conversion: preserve Unicode, reserved characters and native path bytes, and decode percent escapes exactly once. All outgoing paths must be absolute. Regression coverage includes diagnostics lookup, location rendering and rename edits for encoded paths.
- Before each question `refresh_open` syncs every open file that changed on the disk, because a server takes our word for open files. A new text is also told as saved (`didSave`), which starts slow checks such as `cargo check`; tell each text only once.
- Document sync records its version and invalidates cached diagnostic freshness before queueing `didOpen`/`didChange`; waits require a subsequent publish (including empty publishes), with cached diagnostics used only on timeout. Reject publishes carrying a version older than the last sync before replacing cached results or marking them fresh; versionless publishes remain supported. Keep the sync version and publication state under the same diagnostics lock. Register notification waiters before checking freshness to avoid lost wakeups.
- The diagnostics ledger is session-scoped: dedupe must never bleed across sessions.
- `workspace_edit.rs` turns every edit of a server into new texts before anything is written: overlapping edits, reversed ranges, out-of-range lines, unreadable files, files outside of the project (the Git repository around the server's root), and file create/rename/delete resource ops are refused without changing files. Repeated entries for the same file, also through a link, apply in order to its staged text, including changed coordinates. `ocean_runtime::tools::save` then saves all files or none; each path is re-synced once, with an aggregate applied-edit count.
- A server reads a file that is not open by itself, and perhaps too late. And all chats share it, so it can hear of a newer text while it works out an answer. So take `LspClient::sent` before each question; `knew` compares the texts that the answer changes with that, sends what is missing, and the question is asked again. Every change goes through it.
- `rename_file` (`tool/rename.rs`) sends `workspace/willRenameFiles` and saves the import changes and the move together (`save_all_and_move`). A server without this gets no move. One that names no import may only be unable to tell (rust-analyzer, for a move to another folder), and the answer says so.
- `fixes` (`tool/fixes.rs`) lists repairs for a line or symbol, or imports and formatting for a file, as numbered diffs, and `apply` writes one while its files are as they were shown. `apply` also names the file that the list was made for, and any other file is refused: a person, a hook and a rule about paths see no more than the arguments. The list lives in the tool, so for one turn, and a number is never used twice in it. Never send `workspace/executeCommand`: a server's command could do anything, and no diff shows it. A change that needs one is named as left out.
- The first line of an answer that wrote something begins with `renamed ` or `applied `, and each file has a line `<file>: <n> edit(s) applied` or `<file>: moved from <old>`. `ocean-agent/src/session/edits.rs` reads these for the record of a chat's edits.

## Work Guidance

- The in-repo `fake_lsp` binary (mirroring ocean-mcp's `fake_server`) is the deterministic test double; keep it minimal and synchronous.
- The real-server smoke test (`real_rust_analyzer_smoke`) is `#[ignore]`d; run it with `cargo test -p ocean-lsp -- --ignored` when touching client/handshake/quiescence logic.

## Verification

- `cargo test -p ocean-lsp`
- `cargo test --locked -p ocean-lsp --test changes` — file renames, repairs and formatting against `fake_lsp`, which reads its folder once at the start.
- `cargo test -p ocean-lsp --test wait_quiescent` — silent-server grace, short deadline, and repeat waits against `fake_lsp`.
- `cargo test -p ocean-lsp --lib client::tests` — focused client regressions, including lifecycle cleanup and diagnostic version freshness. The diagnostics fixture shares pending requests with `Lifecycle`, matching production ownership.
- `cargo test -p ocean-lsp -- --ignored` (needs rust-analyzer on PATH)
- `cargo check --workspace`

## Child devlog Index

No child boundaries defined within `ocean-lsp/` at this time.
