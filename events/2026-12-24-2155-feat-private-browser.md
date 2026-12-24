# Private browser: what the review found

- worktree: feat/private-browser
- date: 2026-12-24
- time: 21:55 UTC
- agent: claude (Claude Code)
- type: review
- area: ocean-os ocean-browser, ocean-runtime browser tools, ocean-daemon
- validation: on Linux with Chrome 159, all tests of ocean-browser with `legacy-chromium` and `--include-ignored`; the browser tests of ocean-runtime with that feature under Xvfb, `contract_cases` nine times, `browser_isolation`, and the browser tests without the feature; all unit tests of ocean-daemon, `leftover_browsers`, `delete_guard` and `host_sessions`; clippy for ocean-browser, ocean-runtime and ocean-providers; `cargo xtask docs-check`. The new real-Chrome tests fail on the code before. Clippy for ocean-daemon stops on Linux at three findings in files that this branch does not touch.

Main is merged, and everything that asks for the state folder uses `default_state_dir`. The network capture now also closes a request that was still running when its page moved on or its frame was removed; Chrome reports nothing for those, so they stayed `loading`. A tab that got a click or a key gives the focus back at once, so the live view no longer picks a tab in the back, and mouse and keyboard calls take turns. A click by ref lands in a frame that the page has scaled or turned, and `on_screen` follows that as well. It also waits until every process around the frame has drawn the scrolled page: 17 of 200 clicks into a frame within a frame went to the old place, and now none does. Every tab keeps its own last reading, so two tabs can be used side by side.

A folder that the agent chose for downloads has no 500 MB limit, a finished download without a path from Chrome is `completed`, and the list keeps the last 50 that ended. Cleaning up looks at every file by itself, so a new file in an old folder stays.

The shared browser is also a person's. There a tool that asks for no permission only reaches tabs that Ocean has used, and starting a network capture asks first.
