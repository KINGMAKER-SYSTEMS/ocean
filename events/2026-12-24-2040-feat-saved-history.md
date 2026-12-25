# A chat never loses a message; only what the model is sent has a limit

- worktree: feat/saved-history
- date: 2026-12-24
- time: 20:40 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os sessions (ocean-agent, ocean-runtime, ocean-protocol); operator guide
- validation: from `platform/ocean-os` on Linux: `cargo test --locked -p ocean-protocol -p ocean-runtime -p ocean-agent` and `cargo test --locked -p ocean-core -p ocean-daemon` (all pass); `cargo xtask docs-check`; clippy on the three crates reports nothing new (six older findings in ocean-agent's tests stay). Each part of the change was broken on purpose and a test caught it (17 of 17). Not run with a real model.

A session that had never been compacted kept only its newest 200 rows, so one long turn could delete its own request, and most cloud routes saved the shortened copy that they sent. Now `run_prompt` only adds rows, for every provider and client, and shapes a separate copy for the request. A turn that starts over the budget of its model (75% of the window without the reply, at most 300,000 tokens, and under the size at which the provider charges more) hides the oldest messages from the model in one recorded step, down to about a third of the budget. The message in their place says so, and repeats the latest request among them and any earlier summary. The size is the provider's own count where there is one. Between steps each request starts with the same bytes, so the provider's cache holds. Windows under 64,000 tokens still get old tool output blanked, in the request alone. An answer over 64,000 characters that ran into its limit is sent as its two ends, and reasoning that GLM, xAI and Gemini never receive no longer counts as sent. Session files are no longer deleted 90 days after their last change; `OCEAN_SESSION_TTL_DAYS` still sets a limit for an operator who wants one.
