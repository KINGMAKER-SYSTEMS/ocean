# The activity store shows what runs, shrinks, and lets writes through

- worktree: feat/running-list
- date: 2026-12-24
- time: 00:30 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-observatory, ocean-daemon retention loop
- validation: on Linux: `cargo clippy --locked -p ocean-observatory --all-targets -- -D warnings`; the same for `ocean-daemon` reports only three warnings in two files this change does not touch; `cargo test --locked` for `ocean-observatory` (130 passed) and `ocean-daemon` (1,694 passed, 1 ignored), then the store tests and the daemon's Observatory tests ten times more; `cargo xtask docs-check`; `cargo metadata --locked` for both Surface lock files. On macOS: `cargo test --locked -p ocean-observatory` (130 passed). Eleven parts of the change were undone one at a time, and each time one to five tests failed.

Nothing ever ends the row of a chat, or the daemon's own row, in `observatory.db`. The oldest of them stopped retention until the next restart, that restart closed every open chat as `canceled`, and the FLOW panel counted every chat opened since then as working. Rows were never removed, the file never gave space back, and a snapshot read both row tables while holding the lock that every append needs.

Now only a row with a turn id can be unfinished. Retention and the restart sweep look at those rows alone, and a snapshot reports the others as `finished`. A row leaves with its last event, the link to it first. The chats that earlier restarts closed as `canceled` leave the same way, so there is no migration, and neither the tables nor the routes change. Retention removes 1,000 at a time and lets appends in between. Snapshots read through a second, read-only connection, and a checkpoint that meets one leaves the truncation to the next minute.

The file is rewritten once, with `auto_vacuum` on: at the first moment without an unfinished turn, if the disk has room for two copies of what is in it. The daemon asks every minute until that has happened. From then on each removal gives its space back. A turn never waits for the store. The event pump does, and for more than a moment only during that one rewrite.

Two things to know. Finished rows now stay 7 days like their events, not the 30 days of Gate 0 decision 7, which no code ever kept; the decision record says so. And a chat that began more than a week ago has no row of its own any more: a newer turn of it is shown by itself.
