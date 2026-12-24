# One table of what every client is

- worktree: feat/client-texts
- date: 2026-12-24
- time: 00:11 UTC
- agent: claude (opus 5.6)
- type: refactor
- area: ocean-os client names (ocean-core, ocean-agent, ocean-daemon, ocean-tui)
- validation: `cargo fmt -p ocean-core -p ocean-agent -p ocean-agent-sdk -p ocean-daemon -p ocean-tui -- --check`; `cargo check --locked --workspace --tests`; `cargo clippy --locked --no-deps` on those five crates (no finding on a changed line); `cargo test --locked -p ocean-core -p ocean-agent -p ocean-agent-sdk -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp`; `cargo test --locked -p ocean-surface-ui`; `cargo xtask docs-check`. With the old naming rules put back, the new tests fail. The requests of 33 chats under known, unknown, blank and missing names are the same bytes as on main.

`ocean_core::clients` now holds one row per client name: its flag, whether a person types there, where its chats stand in a list, its harness profile, and whether anybody can answer a question. Titles, chat lists, the prompt, the rewind tools, the daemon's tool bundles, and the flag clean-up in the agent and the terminal read that row, and their own lists are gone, so `call-voice` is a person's chat everywhere. AgentsWorld gets three names in place of `factory-console` for everything: `agentsworld-chat` (a person typed it), `agentsworld-thread` (a background chat) and `agentsworld-wake` (a report or a reminder); `GET /health` says `clients: 1` when a daemon knows them. Only a person's client takes over a person's chat. A wake, and the turn Ocean carries on after a restart, runs as the chat it arrives in: name, client text and tools stay the same bytes, and no "surface switch" line is written. Structural edits are the exception: a Surface chat still has them only in turns the person sent. Chats that a restart renamed are listed again once two messages were typed in them. No prompt text changed.
