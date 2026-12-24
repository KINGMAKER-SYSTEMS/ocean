# One table of model facts

- worktree: feat/reply-endings
- date: 2026-12-24
- time: 17:23 UTC
- agent: claude (Claude Opus 5.6)
- type: refactor
- area: ocean-os ocean-providers and ocean-protocol, with ocean-agent, ocean-daemon, ocean-longhouse and ocean-tui; ocean-surface model control and council
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-protocol -p ocean-providers -p ocean-agent -p ocean-longhouse -p ocean-tui -p ocean-daemon`; `cargo clippy --locked --all-targets` on these crates and ocean-hands; `cargo xtask docs-check`; `cd apps/ocean-surface && cargo test --locked -p ocean-surface-ui`. No paid request was made.

`ocean-providers/src/models.rs` now holds the context window, reply length, thinking levels, picture and prompt cache support and list price of every hosted model that Ocean knows by name. The encoders, the resolver, the picker and Longhouse read it, and their own lists of model ids for these facts are gone, as is the second copy of the rule for a local route. An id without a row counts as a newer model of its provider and has no price. Where the list is free to read (the Claude API with a key, Gemini, DeepSeek, Kimi and OpenAI-compatible gateways) a turn asks the route's own server about such a model, waits at most three seconds and keeps the answer for an hour. Discovery reads a gateway's list with the same function, so the picker and the turn agree. `/v1/models` carries the facts of each hosted row, and the TUI picker shows the context window and the API's price of the highlighted model. Longhouse seats speak the wire of their provider, so the Surface council also offers Gemini and xAI models. The prices were compared with each provider's page on 2026-12-24. Saved settings and model names resolve as before.
