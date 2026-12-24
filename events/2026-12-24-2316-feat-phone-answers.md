# Merge the kept results of turns; a message stays the work of its device

- worktree: feat/phone-answers
- date: 2026-12-24
- time: 23:16 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: merge
- area: ocean-daemon connected devices, session messages, ocean-agent, docs
- validation: on Linux, on the merged code: `cargo test --locked` for ocean-daemon, ocean-agent, ocean-core, ocean-store, ocean-agent-sdk, ocean-runtime, ocean-tui, ocean-cli and ocean-acp, and for `ocean-surface-ui` in Surface; `cargo clippy --locked --all-targets` for ocean-daemon, ocean-agent, ocean-core and ocean-store, with no complaint about the changed code; `cargo xtask docs-check`

Merged feat/turn-results. Both branches had changed how a turn starts and goes on after a restart. A message that a restart may resume now keeps the id of the device that sent it beside its saved request, and every turn that goes on after a restart passes one function that looks the device up. If the device was removed, an ordinary turn ends as failed with that reason, and a message ends as interrupted. Sending a message again, from another device or from the computer, starts nothing and does not change whose it is. A resumed turn is denied what needs a yes before anything that was always allowed counts, and it has a list of its own, so an answer from the run before does not live on. `GET /v1/messages` and `GET /v1/messages/{id}` stay closed to devices, because the app reads the session and does not need them. A device can stop a message by its own id. A question that is asked again has a new id on this branch, so the `rev` of a message no longer counts the time of a question. An unnamed program whose command starts with variables is named after the program and not after the first variable.
