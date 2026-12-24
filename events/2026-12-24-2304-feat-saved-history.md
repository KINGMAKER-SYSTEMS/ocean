# One large picture no longer ends a chat with many pictures

- worktree: feat/saved-history
- date: 2026-12-24
- time: 23:04 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os pictures (ocean-protocol, ocean-runtime, ocean-agent, ocean-browser)
- validation: from `platform/ocean-os` on Linux: `cargo test --locked -p ocean-protocol -p ocean-runtime -p ocean-agent -p ocean-browser`, the ocean-browser smoke tests in a real headless Chrome, `cargo test --locked -p ocean-daemon --test agent_turn_max_turns` and `cargo xtask docs-check` (all pass); clippy is clean on ocean-protocol, ocean-runtime and ocean-browser, and reports only older findings in ocean-agent (6) and ocean-daemon (2). With the two calls taken out, the two new tests of ocean-agent fail. A stand-in server that refuses such requests played Claude; no real model was called.

Claude refuses a request with more than 20 pictures, those of earlier turns included, when one of them has a side over 3,000 pixels. Since pictures count at their real cost, a chat can hold that many, and then every turn and `/compact` failed the same way. A request to a Claude model now has a short note in place of each picture that would make it fail; the chat keeps the picture. With 20 pictures or fewer the limit is 8,000 pixels, so a single photo is still seen. The replacement depends on the number of pictures, so the start of the request changes once, when the 21st arrives. An attached PNG or JPEG over 3,000 pixels a side is scaled down once, before the message is saved, so it stays visible in such a chat. A photo keeps the mark that says which side is up. A screenshot of a full page is at most 2,560 pixels tall. New dependency: jpeg-decoder 0.3.2 (MIT OR Apache-2.0).
