# A named agent also survives a restart in a new chat, and rooms say why an agent does not answer

- worktree: fix/agent-names
- date: 2026-12-24
- time: 17:17 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-daemon, ocean-agent, ocean-surface-ui
- validation: on Linux: `cargo test --locked` for ocean-agent, ocean-daemon, ocean-cli and ocean-surface-ui; `cargo clippy --locked --all-targets` for ocean-agent, ocean-daemon and ocean-surface-ui finds nothing in the changed lines; `cargo xtask docs-check`. With each old behaviour put back, the matching runtime test fails

The first turn of a new chat now saves the agent it runs as. After a daemon restart it goes on as that agent, or ends as failed with the reason if the agent is gone. Before, only later turns of a chat did.

In rooms, answering an agent whose folder no longer loads writes the same refusal row as a mention does, and adding such an agent to a shared room gives the reason. A scheduled agent whose folder does not load is tried once per planned wake, not on every scheduler pass, so the room gets one row for each. The room page words both folder refusals.

`ocean agents lint` now also reports a `capabilities` entry that Ocean does not recognise, with the nearest known name, and a list that holds only Room and device grants: it leaves the agent's direct turns without tools. Correcting an `agent.toml` changes the folder's digest, so a room agent must be approved again afterwards.
