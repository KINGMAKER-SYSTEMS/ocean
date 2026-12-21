# ocean-lsp — Code Intelligence

## Purpose

This crate owns the `lsp` agent tool: one action-dispatched tool (status,
diagnostics, definition, references, hover, symbols, rename, reload) backed by
the workspace's own language servers, registered through the same
`CapabilityProvider` seam as MCP.

## Ownership

- **Scope:** `crates/ocean-lsp/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** LSP client lifecycle, server auto-discovery, the `lsp` tool surface, diagnostics dedupe

## Local Contracts

- Dependency direction: `ocean-lsp` depends UP into `ocean-runtime`; `ocean-runtime` must never depend back on this crate.
- A server auto-enables only when BOTH its root marker is present in the workspace AND its binary is on `$PATH` (`servers.rs`). Adding a language is a new `ServerDef` entry — never a code change elsewhere (mechanism over integration long-tail).
- Clients are shared process-wide per `(server, workspace-root)` — never spawn one language server per session.
- `LspClient` owns shared lifecycle control for the child and I/O tasks. Client drop, terminal reader/writer completion, and shutdown cancellation synchronously signal child kill, hand reaping to Tokio, abort tasks and settle pending requests; retained handles reject requests once stopped. Task lifecycle references and reader replies are weak; late task registration after stop aborts immediately. Reload removes clients under the registry lock, then guards the entire removed batch before bounded `shutdown`/`exit` outside it, so cancellation also stops unvisited retained clients. Lifecycle regressions live in `tests/lsp_e2e.rs`; reaping assertions require a running Tokio runtime.
- Positions are addressed by `file + line + symbol substring`, never by character column; an unmatched symbol is an ERROR ("re-read the file"), never a guess.
- A fresh server must be settled via `wait_quiescent` before its first real query — rust-analyzer answers `null` mid-indexing. Trust `experimental/serverStatus quiescent:true` when offered; otherwise require the `$/progress` active count to hold at zero for the settle window.
- Server→client requests MUST be answered (`workspace/configuration` gets one null per asked item) — rust-analyzer stalls its startup pipeline on an unanswered `window/workDoneProgress/create`.
- File URIs use `url::Url` filesystem conversion: preserve Unicode, reserved characters and native path bytes, and decode percent escapes exactly once. All outgoing paths must be absolute. Regression coverage includes diagnostics lookup, location rendering and rename edits for encoded paths.
- Document sync records its version and invalidates cached diagnostic freshness before queueing `didOpen`/`didChange`; waits require a subsequent publish (including empty publishes), with cached diagnostics used only on timeout. Reject publishes carrying a version older than the last sync before replacing cached results or marking them fresh; versionless publishes remain supported. Keep the sync version and publication state under the same diagnostics lock. Register notification waiters before checking freshness to avoid lost wakeups.
- The diagnostics ledger is session-scoped: dedupe must never bleed across sessions.
- `rename` with `apply:true` reads and stages every file before writing any: overlapping edits, reversed ranges, out-of-range lines, unreadable files, and file create/rename/delete resource ops are refused without changing files. Repeated entries for the same decoded path apply in order to its staged text, including changed coordinates; each target is committed and re-synced once in first-seen order, with an aggregate applied-edit count. Distinct paths are not canonicalized or resolved as filesystem aliases. Commit-time I/O failures report the failed path and all already-written paths; writes are not rolled back.

## Work Guidance

- The in-repo `fake_lsp` binary (mirroring ocean-mcp's `fake_server`) is the deterministic test double; keep it minimal and synchronous.
- The real-server smoke test (`real_rust_analyzer_smoke`) is `#[ignore]`d; run it with `cargo test -p ocean-lsp -- --ignored` when touching client/handshake/quiescence logic.

## Verification

- `cargo test -p ocean-lsp`
- `cargo test -p ocean-lsp --test wait_quiescent` — silent-server grace, short deadline, and repeat waits against `fake_lsp`.
- `cargo test -p ocean-lsp --lib client::tests` — focused client regressions, including lifecycle cleanup and diagnostic version freshness. The diagnostics fixture shares pending requests with `Lifecycle`, matching production ownership.
- `cargo test -p ocean-lsp -- --ignored` (needs rust-analyzer on PATH)
- `cargo check --workspace`

## Child devlog Index

No child boundaries defined within `ocean-lsp/` at this time.
