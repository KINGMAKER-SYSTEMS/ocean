time: 2026-12-20 23:58 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

Local servers reached as `openai-compatible` (the usual way a local Ollama,
llama.cpp or oMLX server is configured) are now gated like `ollama` and
`llama-cpp` when the base URL is loopback or is named in
`OCEAN_LOCAL_PARALLEL`. `openai` and remote compatible routes are unchanged.

Validation: `tests/local_contention.rs` gained a 5-turn loopback
`openai-compatible` scenario. On the previous commit it fails (requests
re-sent, turns without a reply); now 5/5 replies, 5 requests.
`cargo test -p ocean-protocol` all pass; clippy clean on the lib and the test;
`cargo xtask docs-check` PASS.
