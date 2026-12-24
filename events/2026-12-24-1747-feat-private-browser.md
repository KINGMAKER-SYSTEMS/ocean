# A private browser always ends cleanly

- worktree: feat/private-browser
- date: 2026-12-24
- time: 17:47 UTC
- agent: claude (Claude Code)
- type: fix
- area: ocean-os ocean-browser, ocean-runtime browser pool, ocean-daemon start (#2018, #2019, #2020)
- validation: `cargo test --locked -p ocean-browser --features legacy-chromium` on macOS and Linux, the same with `-- --ignored` on real Chrome (Linux), `-p ocean-runtime --features legacy-chromium` for `tools::browser` and `browser_isolation`, `-p ocean-daemon --features legacy-chromium --test leftover_browsers`, clippy with and without the feature, `cargo xtask docs-check`.

One owner (`ocean-browser/src/process.rs`) now holds a Chrome that Ocean started, from before the first wait. Ending it means: ask it to quit, wait two seconds, kill its process group, reap it, delete its private profile. That runs on a plain thread, so a cancelled start or a stopped runtime no longer leaves Chrome or its helpers running. `BrowserHandle::close` returns to every caller only when all of that is done, and a closed handle stays closed and forgets its captures.

Ocean attaches to a running Chrome only when what answers on the saved port names the same DevTools path as the profile's own file. Profiles are copied on a blocking thread. Ocean builds Chrome's command line itself; headless starts no longer also pass the old headless flag.

At start the daemon ends the Chromes and deletes the `ocean-chrome-<pid>-*` profiles of an Ocean that is gone. A process is signalled only when one of its arguments is exactly that profile as its user data directory; a live owner, another name, a link or another user's folder is left alone.

`tests/lifecycle.rs` runs `examples/fake_browser.rs`, a small program that behaves like Chrome's start and DevTools, in place of the shell script used before.
