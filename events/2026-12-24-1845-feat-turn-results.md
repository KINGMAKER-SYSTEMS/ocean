# Turns that a restart cut off follow the new rule for agents that are gone

- worktree: feat/turn-results
- date: 2026-12-24
- time: 18:45 UTC
- agent: Claude Opus 5.6
- type: merge
- area: ocean-os ocean-daemon, ocean-agent, docs
- validation: on Linux, on the merged code: `cargo test --locked` for ocean-daemon, ocean-agent, ocean-agent-sdk, ocean-core, ocean-store, ocean-runtime, ocean-acp and ocean-tui; `cargo clippy --locked --all-targets` for all eight, with no complaint about the changed code; `cargo xtask docs-check`. With the merged behaviour undone in two places, four tests failed

Merged main, where a wrong agent name now stops the turn. Both changes had rewritten how a turn goes on after a restart. A turn without a `message_id` whose agent is gone ends as failed with the reason, in its session and as a `turn_finished` event. Ocean still starts nothing once it shuts down.

A turn with a `message_id` and `on_restart: "resume"` ends as `interrupted` with `daemon_restarted` in that case, in its message and in its session, like every other turn that a restart ends. Its caller reads one short code, and gets the reason when it sends the work again. A new test holds this.

One test of the first turn of a session is gone, because main brought the same check.

Main landed connected devices, extension changes and the search engine in the meantime, and was merged a second time. The daemon now has 178 routes. A connected device cannot reach the two message reads, because the device door opens only what it lists.
