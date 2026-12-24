# Model ids of a configured server, and main merged

- worktree: feat/reply-endings
- date: 2026-12-24
- time: 20:18 UTC
- agent: claude (Claude Opus 5.6)
- type: review
- area: ocean-os ocean-daemon session model selection; ocean-protocol providers and failure table
- validation: `cd platform/ocean-os && cargo check --locked --workspace --all-targets`; `cargo clippy --locked --all-targets -- -D warnings` on ocean-protocol, ocean-providers, ocean-runtime, ocean-longhouse and ocean-agent-sdk; `cargo clippy --locked --all-targets` on ocean-agent, ocean-daemon and ocean-tui (every warning is on a line of main that this branch does not change); `cargo test --locked` on ocean-protocol, ocean-providers, ocean-runtime, ocean-agent, ocean-agent-sdk, ocean-longhouse, ocean-daemon and ocean-tui; `cargo xtask docs-check`; `cd apps/ocean-surface && cargo test --locked -p ocean-surface-ui`. The new cases of `session_create_and_config_accept_the_bare_id_of_a_discovered_model` fail with the old rule. No paid request was made.

A model server can list an id that the model table knows as retired, off the menu or spelled another way, such as `minimax/minimax-m2`, `openai/gpt-5.5` or `anthropic/claude-haiku-4.5`. A session pin on it went to the hosted provider. Now only a bare id and the exact id of a menu route skip the configured endpoints; every other qualified id that an endpoint lists is refused with the endpoint's qualified id, and one that no endpoint lists keeps its hosted provider. The merge of main keeps both sides of the provider adapters: main's one reader of a refused response, its stated waits and its `tool_choice` for the last round, with this branch's system prompt at the start of the Codex input, its table of model facts and its shared HTTP client. A second merge brought the session changes of main: compaction reads the active messages with main's function and still loads an idle Ollama model only when there is something to summarize.
