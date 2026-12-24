# The Connect page follows a new link in the same tab and keeps the number

- worktree: feat/phone-page
- date: 2026-12-24
- time: 20:09 UTC
- agent: claude (Claude Opus 5.6)
- type: bug-report
- area: ocean-os ocean-daemon (connected devices), docs
- validation: the Node tests for `connect.js` passed, and the two new cases fail with the script from before. After the merge of main, `cargo test --locked -p ocean-daemon` and `cargo xtask docs-check` passed on Linux; clippy names three places, all in files that this branch does not change. A real Chrome on Linux opened the page from a small fake Ocean: second link in the same tab, tap, browser closed and started again, storage cleared.

A review of the Connect page found two gaps. A second link opened in the same tab changes only the part after `#`, so the page never saw the new code, and the code stayed in the address and the history. The page now loads again. The number to type was kept only as long as the tab, so a phone that closed the app while it waited came back to an empty form with a code that was already used up. The number is now kept beside the device's cookie and is shown again. If it is missing all the same, the page says to make a new code. The project map now names the door as a host of the web app.
