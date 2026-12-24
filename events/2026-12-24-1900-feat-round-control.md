# Send a round again when the login hub restarts or a reply breaks off behind it

- worktree: feat/round-control
- date: 2026-12-24
- time: 19:00 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os login hub (ocean-daemon relay, ocean-protocol client); operator guide
- validation: from `platform/ocean-os` on Linux: `cargo test --locked -p ocean-protocol -p ocean-runtime` (1,153 pass); `cargo test --locked -p ocean-daemon` (all pass except one new test, whose fixture was wrong; corrected, then `hub_relay` passes seven times in a row); clippy with `-D warnings` on ocean-protocol and ocean-runtime; clippy on ocean-daemon reports nothing in the changed file; `cargo xtask docs-check`. Each part of the change was broken on purpose and a test caught it (6 of 6). Not run against a real hub or a real model.

Review of the last step found two gaps behind a login hub. A hub that shut down while it waited to ask the provider again told its client that the request was cancelled, which is final, so a turn lost its finished rounds although the hub was back a moment later. It now answers 503 `hub_shutting_down`, which reads as an overload: the client asks again and can move to another provider. Once a reply was open, every failure reached the client as text without a meaning, so nothing was sent again. A reply that the provider or the hub's shutdown cuts off is now cut off for the client too, and gets the one replay it would get without a hub. A refusal inside a reply carries the same `HubRefusal` as one before it, in the text field of the `error` event, so an older client still ends the turn there as before. Other failures keep their text.
