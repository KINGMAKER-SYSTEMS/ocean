# A call asked again is a new question, and a closing door says so

- worktree: feat/phone-answers
- date: 2026-12-24
- time: 20:40 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: review
- area: ocean-daemon approvals and connected devices, ocean-agent agent files, docs
- validation: `cargo test --locked` and clippy for ocean-core, ocean-agent, ocean-daemon, ocean-tui, ocean-cli and ocean-acp; `cargo test --locked -p ocean-surface-ui`; `cargo xtask docs-check`. Each of the three code changes was undone alone, and its test failed.

Corrections after a review of this branch. Within a turn, a call with the same arguments as an earlier one was asked again under the id of the answered question. The terminal takes that for the settled card and showed nothing to answer, which happened when a device that had said "always allow" was removed. Every question now has an id of its own, and the memory of earlier ones is gone. When the door closes or Ocean stops, a request that is still being answered gets `503 door_closed` instead of `401 device_not_connected`, because the device is still in the list and must not be told to join again. An unnamed program of an agent keeps the name of its file when its path contains a space; only when no such program exists does the first word of `command` count, so arguments still never reach the name. The ecosystem contract now names both route lists of the door, and the operator guide says that helpers and background programs go on after a device is removed.
