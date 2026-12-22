# Voice: spoken notice after a grace period on provider_waiting

- worktree: factory/2383-voice-play-a-spoken-notice-or-ea-08de19
- date: 2026-12-22
- time: 06:13 UTC
- agent: claude (claude sonnet)
- type: feat
- area: ocean-surface ui voice (#2383)
- validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui wait_notice` (5 passed); `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui provider_` (7 passed); `rustfmt --check` on `wait_notice.rs`.

The surface now consumes the daemon's `provider_waiting` frame. When a wait reaches `WAIT_NOTICE_GRACE_S` (15 s) with no assistant text in the turn, voice speaks one short line once per turn. Shorter waits and later reports for the same turn stay silent.
