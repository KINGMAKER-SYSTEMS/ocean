# Pending canonical ledger receipt

Canonical ledger append deferred: this factory run is restricted to this working copy; do not create or append a worktree-local `events.md`.

- 2026-12-01 23:51 | agent: ocean-codex | type: fix | area: ocean-protocol | worktree: factory/267-openai-compatible-tool-calls-are-afc33a | issue: #267 | Promote structured Chat Completions tool calls for explicit stop/function_call finishes; preserve incomplete/filtered/unknown/missing-reason behavior. Added HTTP/SSE fixture coverage and updated owning contract. Validation: `cd platform/ocean-os && cargo test -p ocean-protocol` — 198 unit tests and 5 integration tests passed; `cargo fmt -p ocean-protocol` passed.
