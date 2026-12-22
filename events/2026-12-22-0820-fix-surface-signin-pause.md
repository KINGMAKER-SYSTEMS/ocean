# Surface sign-in pauses after repeated failures, and each login has its own session

- worktree: fix/surface-signin-pause
- date: 2026-12-22
- time: 08:20 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-surface proxy
- validation: `cargo test --locked -p ocean-surface-proxy`; `cargo clippy --locked -p ocean-surface-proxy --all-targets -- -D warnings`; the built proxy run on a free local port with a temporary secret file.

Five wrong passwords in a row pause sign-in for 30 seconds, doubling with each further failure up to 15 minutes. The login form and HTTP Basic share the limit, which survives a restart. Signed-in sessions are not paused, and a browser that has signed in before has a count of its own. Each login gets its own random session, stored as a digest with a 30-day expiry; signing out ends that session on the server and changing the login ends all of them. Browsers that are already signed in stay signed in.
