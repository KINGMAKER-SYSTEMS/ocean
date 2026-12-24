# Pictures count the same everywhere, and a step repeats what the person really asked

- worktree: feat/saved-history
- date: 2026-12-24
- time: 22:25 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os sessions (ocean-runtime, ocean-agent, ocean-core); restart continuation (ocean-daemon)
- validation: from `platform/ocean-os` on Linux, with main merged: `cargo test --locked -p ocean-core -p ocean-protocol -p ocean-providers -p ocean-runtime -p ocean-agent` and `cargo test --locked -p ocean-daemon` (all pass); `cargo xtask docs-check`; clippy reports nothing in the changed code. Each fix was taken out once and a test failed (8 of 8). Not run with a real model.

A review of the saved history found chats that still lost messages in what the model is sent. The trim of each request and the check of `/compact` counted a picture by its base64, up to 16 times what the new budget counts. So a chat with a few screenshots lost its oldest messages in every request, without a note, and `/compact` refused it. All three count with one rule now, and a turn whose request the trim would still cut records a step first. A chat that an earlier version compacted has only its summary left of the older messages; a step that hides that summary now repeats it. The notice above such a summary and the message with which the daemon continues a turn after a restart no longer pass for the latest request of the user, unless that message holds the only copy of it; the handover, `/compact` and a step share the rule. A picture in a repeated request stays if it fits by its real cost. The size at which a provider charges more for a long prompt now comes from the price table that main brought. Before a daemon with this change runs, AgentsWorld has to read `model_rounds` of a session: it takes 200 messages for a session that was cut, and would count such a job as if it had used all its steps.
