# Per-session browsers, remote browser-pool backend, operator take-over

- worktree: ec/ocean-vm-rust-remote-browser
- date: 2026-12-21
- time: 09:06 EST
- agent: Claude Code (claude-fable-5-2)
- type: feature
- area: platform/ocean-os/crates ocean-browser, ocean-runtime tools/browser, ocean-providers, ocean-agent config, ocean-daemon routes (#1996, #1978)
- validation: `cargo fmt --check` on the five touched crates; `cargo clippy --locked -p ocean-runtime -p ocean-browser -p ocean-agent -p ocean-providers -p ocean-daemon -- -D warnings` in default features and with `--features ocean-daemon/legacy-chromium`; `cargo test --locked -p ocean-runtime --lib tools::browser` (default and `--features legacy-chromium`); `cargo test --locked -p ocean-browser --features legacy-chromium`; `cargo test --locked -p ocean-agent --lib browser_`; `cargo test --locked -p ocean-providers --lib browser_pool_token`; `cargo test --locked -p ocean-daemon --bin ocean-daemon -- router_contract browser_boxes`. `clippy --all-targets` fails only in test code this change does not touch, and `cargo test -p ocean-runtime capability::tests` has 2 failures (an extra machine-provided `ast_grep` tool); both were reproduced unchanged on a detached worktree of `origin/main` 4e1d490e.

Each Ocean session now drives its own browser instead of sharing one visible Chrome.

- Local (default): a lazily launched headless Chrome per session on a private temp profile, at most `max_sessions` at once (`browser_busy:` beyond), closed after `idle_secs` without a tool call. The 19 `browser_*` tool names and schemas are unchanged in both build modes; default builds still compile no Chromium code.
- Remote: `[browser] backend = "remote"` with `pool_url` leases a browser computer from the browser pool on a session's first browser tool call, connects over CDP, renews the lease while in use and gives it back on close, idle or daemon shutdown. The bearer token comes from the auth file `browser-pool` block or `OCEAN_BROWSER_POOL_TOKEN`. A pool failure is `browser_host_unavailable: <reason>`; no local fallback unless `fallback_local = true`.
- Operator: `GET /v1/browser/boxes` lists leased computers with the watch link only (`vnc_view_url`); the control link (`vnc_url`) is returned only by the operator-gated takeover `POST`; `POST`/`DELETE /v1/browser/boxes/{session_id}/takeover` (operator header) starts, refreshes or ends a takeover. While it runs the session's browser tools answer `browser_operator_control:`; a takeover that is not refreshed for `takeover_ttl_secs` (default 120) ends by itself. Route baseline 158 -> 161.

Knobs for the old behaviour: `[browser] headful = true` opens a visible window per session (the cockpit extension loads only then); `[browser] seed_profile = "/path"` starts each session from a copy of a logged-in profile (works on the remote backend, where the path is on the pool host; the local copy step is still pending, so local sessions start logged out and the old `chrome-profile` logins are not reused).

Not covered: `/v1/browser/screencast` and `/v1/browser/input` still look at the old shared profile, so they report `no-browser` for the new per-session browsers (they never show another session's browser). Making them follow the requesting session needs a session id on that frozen client contract plus Surface proxy and UI changes; a design note with the size is in the lane report; seed-profile copying for local browsers is still the pending work in `prepare_isolated_profile`; nothing closes a browser when a session is deleted because the daemon has no session-delete route (idle reap and shutdown do it).
