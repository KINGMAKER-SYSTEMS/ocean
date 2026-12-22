# Wait longer for a local model's first token without resending

- worktree: factory/2288-wait-longer-for-a-local-model-s-d9eed7
- date: 2026-12-21
- time: 15:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix + test
- area: platform/ocean-os/crates/ocean-protocol OpenAI-compatible provider, OPERATIONS.md (#2288, part of #2263)
- validation: `cargo test -p ocean-protocol --test local_first_token`; `cargo test -p ocean-protocol providers::openai`; `cargo xtask docs-check`.

Local routes (mesh, ollama, llama-cpp, loopback openai-compatible) wait up to `OCEAN_LOCAL_FIRST_TOKEN_SECS` (default 600) for the first streamed chunk, then the normal stall window between chunks. First-token silence on a local route is not retried; it fails once with a 503 "local model unavailable". A reply with `finish_reason` already seen survives a late `[DONE]`. Cloud routes keep their timeouts. Ported tests/local_first_token.rs from ec/local-contention-evidence (PR #2263).
