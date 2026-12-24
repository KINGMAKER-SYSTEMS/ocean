# Build video and map cards from elements

- worktree: feat/person-approvals
- date: 2026-12-23
- time: 21:52 UTC
- agent: claude (Claude Opus 5.6)
- type: fix
- area: ocean-surface video and map cards
- validation: the component, link, Markdown, `html_text` and stylesheet tests of `cargo test --locked -p ocean-surface-ui`; `cargo clippy --locked -p ocean-surface-ui --target wasm32-unknown-unknown -- -D warnings`; `trunk build --locked`; `node scripts/social-cards.test.mjs`; `cargo xtask docs-check`; the cards opened in headless Chrome.

`index.html` builds the agent's TikTok, Instagram and map cards from elements, so an address, a place or a query reaches the page as an attribute or as text. `classify_video` picks a player by the host of an `https://` address, and the page checks the host again before it runs a platform's script. Media files still play from the web and from Ocean's own address. Any other web address is a link, and anything else is plain text; that includes a platform address written with `http://` or without a scheme. `tests/html_text.rs` keeps `inner_html` for rendered Markdown only and keeps HTML text out of the page script.
