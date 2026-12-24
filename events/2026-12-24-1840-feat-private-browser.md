# Pages are read whole, with their frames

- worktree: feat/private-browser
- date: 2026-12-24
- time: 18:40 UTC
- agent: claude (Claude Code)
- type: feature-request
- area: ocean-os ocean-browser, ocean-runtime browser tools
- validation: `cargo test --locked -p ocean-browser --features legacy-chromium`, the same for `smoke` and `whole_page` with `-- --ignored` on real Chrome (Linux), `-p ocean-runtime --features legacy-chromium` for `tools::browser` and `browser_isolation`, the browser tool tests and clippy without the feature too, `cargo xtask docs-check`.

`browser_read_page` read the top document, the elements inside the window and the first 1,500 to 6,000 characters. It now reads all text and elements of the page, of its open shadow roots and of up to 200 frames, also those of other sites, and keeps that reading in the browser handle. An answer is one part of it, as large as before: `next` and `from` go on in the same reading, and `find` returns only the places with some words. When the page has changed in between, the old reading still goes on and says so. Whatever is missing, such as a frame that did not answer or anything over a limit, is named in the text.

`ocean-browser/src/frames.rs` drives all frames alike over a short DevTools connection of its own, because chromiumoxide sends no commands to a frame in another process. A ref names its frame, and a click by ref scrolls there, waits until the element stands still, and adds the position of the frame. `ocean-browser/src/reading.rs` holds the pure part.
