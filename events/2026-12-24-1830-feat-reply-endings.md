# Retired and unknown model names after the table of model facts

- worktree: feat/reply-endings
- date: 2026-12-24
- time: 18:30 UTC
- agent: claude (Claude Opus 5.6)
- type: review
- area: ocean-os ocean-providers, ocean-agent, ocean-daemon, ocean-protocol, ocean-longhouse and ocean-tui
- validation: `cd platform/ocean-os && cargo clippy --locked --all-targets` on the crates below; `cargo test --locked -p ocean-providers -p ocean-protocol -p ocean-agent -p ocean-agent-sdk -p ocean-longhouse -p ocean-runtime -p ocean-tui -p ocean-daemon -p ocean-acp`; `cargo xtask docs-check`. No paid request was made.

Corrections after the review of the table of model facts. A session on a model that Ocean does not know by name keeps its provider when it is resumed: the resolver and the catalog now ask one rule which ids a provider takes. The table keeps the ids of retired models apart from other spellings of a name, so a turn with `exact_model` that names a retired model is refused with the name of its successor, while every other turn, saved session and setting still runs on the successor. An agent's fallback list that holds a retired id allows the successor, and the terminal takes the daemon's answer to a pin on such an id as its own change. Compaction no longer loads an idle Ollama model to find out that there is nothing to summarize; when there is, the load is inside its time limit. Longhouse seats think as little as their model can, get room to answer when the model cannot stop thinking, and say so in the log when they answer nothing. GPT-5 models before 5.4 have their 400,000-token window, and the three GPT-5 pro models have rows with the levels that OpenAI's pages list.
