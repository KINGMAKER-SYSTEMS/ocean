# Repair provider failures, model lists and limits

- worktree: feat/reply-endings
- date: 2026-12-23
- time: 21:56 UTC
- agent: claude (Claude Opus 5.6)
- type: fix
- area: ocean-os ocean-protocol and ocean-providers, with the callers in ocean-agent and ocean-runtime
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-protocol -p ocean-providers -p ocean-agent -p ocean-runtime`; `cargo test --locked -p ocean-daemon`; `cargo test --locked -p ocean-tui`; `cargo clippy --locked --all-targets` on the four crates; `cargo check --target x86_64-pc-windows-gnu -p ocean-protocol`; `cargo xtask docs-check`. No paid request was made.

An error that a provider puts on a choice, a MiniMax `base_resp` inside a stream, a Claude refusal and a failed Grok, Cursor or Antigravity run now end a turn with a typed reason instead of an empty or cut-off answer. Tool calls that arrive without an id, or as DeepSeek text, get an id that is unique in the conversation. Every effort level that a client offers now builds a different request in the words of that provider's current guide. MiniMax and the whole Kimi K3 series get their own earlier reasoning back, as DeepSeek already did. Model names, aliases, context windows, reply lengths and picture support were compared with each provider's page and live in one table; ids that a provider retired run on the model it names as the successor. GPT-5 and later use the Responses API with an API key. A turn on an idle Ollama model loads it first, so the chat is fitted to the real window, and an `openai-compatible` server on the operator's own network counts as local. The Anthropic key in the environment stays on Anthropic's own route, `OCEAN_KIMI_CODING_BASE_URL` sets the Kimi Code address, and a native CLI that is too slow to answer on a busy machine keeps its last known status. All model rounds share one HTTP client and its open connection. `ocean-protocol` compiles for Windows again.
