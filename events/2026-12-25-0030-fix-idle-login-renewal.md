# An idle daemon renews its expired login

- worktree: fix/idle-login-renewal
- date: 2026-12-25
- time: 00:30 UTC
- agent: claude (Claude Code), opus 5.6
- type: bug report
- area: ocean-os ocean-agent, ocean-daemon
- validation: four new daemon tests, of which the three for `/ready` were shown to fail without the change; the login, model catalog and hub tests of ocean-daemon, four runs in a row (one earlier run failed in `model_catalog_list_preserves_picker_shape_and_readiness_fields`, which reads the native CLIs of the computer twice and compares; it did not fail again); the login and readiness tests of ocean-agent; an independent review of the first version; `cargo xtask docs-check`.

On a Mac the updater had rejected 12 builds in a row since 23 December, and each rollback too. The login of the selected model had expired between two updates. Ocean renewed its own login only when a turn began, so the restarted daemon reported a missing credential on `/ready` until the updater gave up.

`/ready` now renews the login of the selected model when that model has no credential. Requests share one renewal and wait for at most two seconds, within the three that the updater allows. The review found that a daemon ending during a slow renewal could lose the rotated refresh token, so the end of the daemon waits for it for at most five seconds.

Not changed: a renewal that fails is tried again after 60 seconds, which is also how long the updater waits, so one failure of the network at that moment still rejects a build.
