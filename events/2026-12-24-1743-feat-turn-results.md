# Resume a cut-off turn only when its caller asked for it

- worktree: feat/turn-results
- date: 2026-12-24
- time: 17:43 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-core, ocean-agent-sdk, ocean-agent, ocean-runtime, ocean-store, ocean-daemon
- validation: on Linux: `cargo test --locked` for ocean-core, ocean-store, ocean-agent-sdk, ocean-runtime, ocean-agent, ocean-acp, ocean-tui and ocean-daemon; `cargo clippy --locked --all-targets` for all eight, with no complaint about the changed code; `cargo xtask docs-check`; ten corrections were undone one at a time, and each time a test failed

A message without `on_restart` now means `stop`. A caller that sends a `message_id` and does not know the field goes on by itself after a restart, so a turn that Ocean resumed beside it would do the same work twice in one folder. Ocean resumes a cut-off turn only for a caller that sent `on_restart: "resume"`, and saves the request of such a turn only.

A planned shutdown could also lose a turn that was to be resumed. When the cancel arrived while the turn was opening a request to its model, the turn ended as `provider_error` instead of `cancelled`. A provider's own cancel error is now the same as any other cancel, in one conversion for the whole runtime.

A turn now reads as `running` until its session is free. Before, any other turn that ended could wake a waiting caller too early, and the caller's next turn was refused as busy. A refusal that could not be saved is answered with `message_lookup_failed`, because the next daemon could still run the turn. Cancelling a turn without a `message_id` no longer waits for the table. The `reason` of a turn whose end is taken from its session file is the same short code as otherwise. The list of messages reads an index instead of sorting the table. Several tests that would not have noticed a missing wake-up or a wrong clean-up now do.
