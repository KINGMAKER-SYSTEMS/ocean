# Random hashed session per Surface sign-in

- worktree: factory/2523-issue-a-random-hashed-session-to-793983
- date: 2026-12-22
- time: 08:24 UTC
- agent: claude (claude sonnet)
- type: fix
- area: apps/ocean-surface/crates/ocean-surface-proxy src/session_store.rs, src/main.rs (#2523)
- validation: `cargo test -p ocean-surface-proxy` (102 passed), `cargo clippy -p ocean-surface-proxy --all-targets -- -D warnings`, `cargo fmt -p ocean-surface-proxy --check`

Replaced the single derived session token with one random token per successful login. The token is 32 bytes from `getrandom`, base64url-encoded into the unchanged `ocean_session` cookie. The proxy keeps only a SHA-256 hash, an expiry, and a fingerprint of the session secret plus configured credentials, behind a `Mutex` on `AppState`. Lookups are constant-time, expired records are pruned, and logout removes only the presented session. Records persist in a mode-0600 `surface-session-records.json` beside the session secret, so restarts keep installed PWAs signed in; changing the secret or the username/password invalidates them. Origin, Host and device checks remain outside sign-in. `build_contract_test_app` keeps its signature and registers the given token.
