# The door serves the web app and a Connect page

- worktree: feat/phone-page
- date: 2026-12-24
- time: 19:26 UTC
- agent: claude (Claude Opus 5.6)
- type: feature
- area: ocean-os ocean-daemon (connected devices), ocean-surface (web app, service worker), docs
- validation: `cargo test --locked -p ocean-daemon`, `cargo test --locked -p ocean-surface-ui` and `cargo xtask docs-check` passed on Linux; clippy reports nothing in the changed files; the Node tests for `connect.js` and `sw.js` passed. The app from `trunk build --release --locked` was served by a real daemon with exactly this policy to a real Chrome on Linux, with a script in the place of `tailscale`: join, chat with cards, reload. Chrome blocked no script of Ocean's, and it blocked every script written into the page. Not tried on a phone or with Safari yet.

A phone had nothing to open at the door for connected devices. Now whoever passes its first check gets the web app from the folder that `OCEAN_WEB_DIR` names, and a Connect page that works without the app. The page sends the code only after a tap, shows the number to type on the computer, waits for the yes, and goes on to the chat that the code names or to the page the person came from, never to another site. On an iPhone in Safari it says to use the Home Screen first. The app sends a device that is not connected to this page. The files are read and compressed once when the door opens, and a request never becomes a path on the disk. A content security policy with the hash of each script in `index.html` lets only Ocean's own scripts run, so a hole in a card cannot approve work. TikTok and Instagram cards show their link there, YouTube offers a link in place of its player because it is not told who asks, and maps and calls say that they are not available. The door stays closed until a person opens it. A test of the device list failed in about one of 25 runs, because it took a part of the date in the log for the number on the phone; it now skips dates.
