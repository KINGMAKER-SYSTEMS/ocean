# Per-session browsers, remote browser-pool backend, operator take-over

- worktree: ec/ocean-vm-rust-remote-browser
- date: 2026-12-21
- time: 09:06 EST
- agent: Claude Code (claude-fable-5-2)
- type: feature
- area: platform/ocean-os/crates ocean-browser, ocean-runtime tools/browser, ocean-providers, ocean-agent config, ocean-daemon routes (#1996, #1978)
- validation: `cargo fmt --check` on the five touched crates; `cargo clippy --locked -p ocean-runtime -p ocean-browser -p ocean-agent -p ocean-providers -p ocean-daemon -- -D warnings` in default features and with `--features ocean-daemon/legacy-chromium`; `cargo test --locked -p ocean-runtime --lib tools::browser` (default and `--features legacy-chromium`); `cargo test --locked -p ocean-browser --features legacy-chromium`; `cargo test --locked -p ocean-agent --lib browser_`; `cargo test --locked -p ocean-providers --lib browser_pool_token`; `cargo test --locked -p ocean-daemon --bin ocean-daemon -- router_contract browser_boxes`. `clippy --all-targets` on ocean-runtime fails on files this change does not touch (`tools/hashline_edit.rs`, `output_meta.rs`), in both feature modes, before and after.

Each Ocean session now drives its own browser instead of sharing one visible Chrome.

- Local (default): a lazily launched headless Chrome per session on a private temp profile, at most `max_sessions` at once (`browser_busy:` beyond), closed after `idle_secs` without a tool call. The 19 `browser_*` tool names and schemas are unchanged in both build modes; default builds still compile no Chromium code.
- Remote: `[browser] backend = "remote"` with `pool_url` leases a browser computer from the browser pool on a session's first browser tool call, connects over CDP, renews the lease while in use and gives it back on close, idle or daemon shutdown. The bearer token comes from the auth file `browser-pool` block or `OCEAN_BROWSER_POOL_TOKEN`. A pool failure is `browser_host_unavailable: <reason>`; no local fallback unless `fallback_local = true`.
- Operator: `GET /v1/browser/boxes` lists leased computers; `POST`/`DELETE /v1/browser/boxes/{session_id}/takeover` (operator header) starts, refreshes or ends a takeover. While it runs the session's browser tools answer `browser_operator_control:`; a takeover that is not refreshed for `takeover_ttl_secs` (default 120) ends by itself. Route baseline 158 -> 161.

Not covered: the Chrome extension side panel and `/v1/browser/screencast` still look at the old shared profile, so they report no browser for the new per-session browsers; seed-profile copying for local browsers is still the pending work in `prepare_isolated_profile`; nothing closes a browser when a session is deleted because the daemon has no session-delete route (idle reap and shutdown do it).
