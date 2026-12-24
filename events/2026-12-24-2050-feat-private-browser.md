# Downloads and network answers that are really there

- worktree: feat/private-browser
- date: 2026-12-24
- time: 20:50 UTC
- agent: claude (Claude Code)
- type: feature-request
- area: ocean-os ocean-browser, ocean-runtime browser tools
- validation: on Linux with Chrome 159, `cargo test --locked -p ocean-browser --features legacy-chromium -- --include-ignored`, and in ocean-runtime with the same feature `contract_cases` (three visible Chromes under Xvfb), `tools::browser`, `browser_isolation` and the leased-browser test; the browser tests of ocean-runtime and ocean-agent without the feature, `leftover_browsers` and `device_actions` of ocean-daemon, clippy for ocean-browser, ocean-runtime and ocean-providers, `cargo xtask docs-check`.

Chrome never reported a download, because Ocean did not ask for the events, and all chats shared one temp folder. Downloads are now set on the browser from its start. A private browser writes into a directory that goes away with it, and a complete file moves to the chat's own folder under `browser-files` in the state folder: at most 500 MB, deleted after seven days. The shared browser keeps files where a person expects them, and a leased one says that they stay on its computer. `browser_downloads` waits up to 30 seconds and gives a path only for a file that is there.

The network capture listed answers of one tab when their headers came and asked for a body later, when Chrome had often forgotten it. It now has a DevTools connection of its own, listens to every tab and frame before they load, and keeps text and JSON the moment they are complete. The list says what was dropped, which tabs were loaded before, and what became of each body. Request headers, request bodies and cookies are never kept.

Every tool that acts on a page takes an optional `tab`. One table of calls runs against the shared, the private and the leased browser. It showed that a visible Chrome never answers a click in a tab behind another one and silently drops clicks before a new page is painted; both now work.
