# Give a waiting chat the computer of a chat that has finished

- worktree: factory/2628-give-a-waiting-chat-the-computer-975724
- date: 2026-12-24
- time: 10:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: ocean-os ocean-runtime browser pool (#2628)
- validation: `cargo fmt -p ocean-runtime`; `cargo test --locked -p ocean-runtime --features legacy-chromium --lib tools::browser::`.

When the browser pool is full, `BrowserPool::acquire` closes the browser of the session whose turn ended longest ago and retries once, using the same safety rules as `reap_idle` (shared `may_close`: no running turn, no in-flight acquire, no operator takeover, no desktop use). Otherwise `browser_busy` is unchanged; `release_after_turn_secs` is untouched.
