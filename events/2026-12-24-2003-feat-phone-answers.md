# Connected devices answer approvals, and those allowed may send

- worktree: feat/phone-answers
- date: 2026-12-24
- time: 20:03 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: feature-request
- area: ocean-daemon connected devices and approvals, with ocean-core, ocean-agent, ocean-tui, ocean-cli, ocean-acp and the web client
- validation: `cargo test --locked` for ocean-core, ocean-agent, ocean-daemon, ocean-tui, ocean-cli and ocean-acp; `cargo test --locked -p ocean-surface-ui`; clippy on the same crates; `cargo xtask docs-check`. Ten rules of this change were taken away one at a time, and each time a new test failed. All with the fake Tailnet and a fake model, on free ports and temporary folders.

A device from the owner's list can now answer any waiting call through its door, also for work that started on the computer and for room agents: allow once, always allow, or deny. The operator decided this on 2026-12-23, and both written notes of 2026-10-08 say so. With the right to send it can also start turns and chats, write in rooms, answer cards and use speech; everything else stays closed. "Always allow" is no longer handed to the runtime, where nobody can take it back. The permission policy of each run keeps it with the device that said it and looks that device up at every use, so removing the device ends it and room authority is still checked on every call. It never covers a call that needs a person, manual mode or the launch of a native CLI. A turn that a device sent is watched and cancelled when the device is removed, also after a restart; a request that is still on its way in ends too. The reason that a device without the right to send gives with a deny is dropped, because the agent would read it as a message. Text that a device adds to a turn somebody else started, and its room messages, are not taken back; the operator guide says so. In a commit of its own, the name of an agent's program no longer contains the arguments of its command, which a device could read in a room's agent list.
