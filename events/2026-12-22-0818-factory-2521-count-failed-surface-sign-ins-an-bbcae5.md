# Count failed Surface sign-ins and pause after five in a row

- worktree: factory/2521-count-failed-surface-sign-ins-an-bbcae5
- date: 2026-12-22
- time: 08:18 UTC
- agent: claude (claude sonnet)
- type: feat
- area: apps/ocean-surface ocean-surface-proxy src/main.rs (#2521)
- validation: `cargo test -p ocean-surface-proxy` (104 passed, 0 failed); `cargo clippy -p ocean-surface-proxy --all-targets -- -D warnings` clean

Adds a process-wide `SignInLimiter` on `AppState`. Five consecutive failed operator sign-ins (login form or Basic credentials) start a 30 second pause; each further failure doubles it, capped at 15 minutes. A success resets the count. A paused attempt returns 429 with `Retry-After` and does not compare the password. The login page shows a paused message. A pause start logs one `warn` with channel and pause length only. Signed-in cookie sessions are not affected. The clock is injected so tests can advance time. Origin, Host and device checks are still not part of sign-in.
