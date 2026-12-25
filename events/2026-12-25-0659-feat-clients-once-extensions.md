# Show installed extensions in the terminal and in the web client

- worktree: feat/clients-once
- date: 2026-12-25
- time: 06:59 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-core, ocean-tui and the extension list of ocean-daemon; ocean-surface proxy and web client; operator guide
- validation: on Linux `cargo test --locked` for ocean-core, ocean-agent-sdk, ocean-tui and ocean-daemon, and for ocean-surface-ui and ocean-surface-proxy; Clippy for both workspaces and for the web client on wasm32; `cargo xtask docs-check`; the format checks; `cargo check` of the Windows registry reader. The web panel was looked at in a headless browser at desktop and phone size, against a made-up daemon answer: a list, no extensions, a registry that is being changed and a daemon without the list.

Installed extensions could only be seen as JSON from `ocean extension list`. `/extensions` in the terminal app and *Extensions* in the menu of the web client now list them: name, version, where each is on, and one plain state. The selected one also says why, and names the exact command for the next step. The owner approved both screens, and the A3b amendment records it. Both only read: the daemon takes a change from a terminal on its own machine alone.

Both screens take their words and commands from one file, `ocean-core/src/extensions.rs`, which the web client includes by path. An extension with several services shows the worst of them. A service that the trust does not cover is said to be not running, where the daemon's answer only leaves it out. The command that starts an extension again names every scope it is on in, because the daemon forgets the failures only when it is off everywhere.

The daemon's list could say that an extension is off globally, but not in which projects it is on. Each extension now has `projects`, the registered projects with a setting of their own. An older daemon without that field or without the list is named as such. The web proxy forwards the list and no other extension route, without the operator key, and hands on only the fields that the panel shows; a package's source folder, its grants and process ids stay behind.
