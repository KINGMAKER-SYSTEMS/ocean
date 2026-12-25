# /compact keeps every message and refuses a summary it cannot trust

- worktree: feat/saved-history
- date: 2026-12-24
- time: 19:55 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os sessions (ocean-agent, ocean-runtime); operator guide
- validation: from `platform/ocean-os` on Linux: `cargo test --locked -p ocean-runtime -p ocean-agent` and `cargo test --locked -p ocean-core -p ocean-daemon` (all pass); `cargo xtask docs-check`; clippy on ocean-runtime, ocean-agent and ocean-core reports nothing new (six older findings in ocean-agent's tests stay). Each part of the change was broken on purpose and a test caught it (11 of 11). Not run with a real model.

A compaction could replace a conversation with a summary that had been cut off by its output limit, and in most sessions it deleted the original messages. Now it never removes a saved message: the summary stands for the older ones only in what the model reads, and the session keeps every row from then on. The summary gets up to 16,000 tokens of room instead of a quarter of the model's limit. It is refused, and the session file stays byte for byte as it was, when it was cut off, calls a tool, is empty, or is not under half the size of what it stands for. It is sent as a user message that says a model wrote it, and it repeats the latest request word for word when that request is hidden. In a long turn the summary stays in the request when old tool rounds are dropped. Hidden messages no longer count when Ocean decides whether to blank old tool output. Compacting again right away costs no model call. The 200-row limit of sessions that were never compacted is unchanged here; it goes in the next step.
