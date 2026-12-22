# One proxy owns the Surface sign-in state, and a quiet day starts a new count

- worktree: fix/surface-signin-state-owner
- date: 2026-12-22
- time: 09:38 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-surface proxy
- validation: `cargo test --locked -p ocean-surface-proxy`; `cargo clippy --locked -p ocean-surface-proxy --all-targets -- -D warnings`; two built proxies run on free local ports with one temporary secret file.

Follow-up to #2525. Starting a second proxy with login on the same session secret could replace the running proxy's saved sign-in state. The running proxy now holds a lock on that state until it exits; a second one leaves the file alone, logs a warning and keeps its own sign-ins in memory. The proxy also binds its port before it opens the state, so a start that fails because the port is taken changes nothing. Failed sign-ins used to add up with no time limit; a day without one now starts a new count. The Surface guide now says which count a sign-in clears and how a script should reuse its session.
