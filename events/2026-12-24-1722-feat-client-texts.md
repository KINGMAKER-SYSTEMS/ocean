# Agents are told who reads them and on what screen

- worktree: feat/client-texts
- date: 2026-12-24
- time: 17:22 UTC
- agent: claude (opus 5.6)
- type: feature-request
- area: ocean-os client texts (ocean-core, ocean-agent, ocean-daemon, ocean-tui), ocean-agents profiles
- validation: `cargo check --locked --workspace --tests`; `cargo test --locked --no-fail-fast -p ocean-core -p ocean-agent -p ocean-agent-sdk -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp` (one failure, a new assertion that read the wrong field; corrected and run again with `cargo test --locked -p ocean-agent` and `cargo test --locked -p ocean-daemon --test soak_faults`, all passed); `cargo test --locked -p ocean-surface-ui`; `cargo clippy --locked --no-deps` on the four changed crates (no finding on a changed line); `cargo xtask docs-check`; the courier tests. The full system prompt was printed for every client; no paid model call.

Every client in `ocean_core::clients` now has a short text of facts (`ocean-core/src/clients/*.md`, at most 150 words): who reads the chat, on what screen, what that screen draws, and which components can be answered. It takes the place of the longer prompts in `system_prompt.rs`, which gave orders and did not know factory jobs, rooms, AgentsWorld's chats or Zed: those were told "You are speaking through an unknown client". Where the table says so, the text ends with "Nobody can answer here." A name without a row gets "This client is new to Ocean. Use plain text.", and the name itself does not reach the prompt. A non-empty `assistants/<FLAG>/system.md` in the daemon's configuration folder still replaces a text. The session records which text its latest turn was given, and `GET /v1/sessions/{id}` shows it as `client_profile`: name, `built-in` or `file`, and the first eight digits of the hash. The ten assembled profiles in `packages/ocean-agents/assistants`, their sources, the tool that built them, its checks and `CNVS/tools.toml` are gone: no installation loaded them, and they contradicted the base prompt. What was useful in them (length per screen, Slack's marks, what a canvas is) is in the new texts. `bonzai` stays.
