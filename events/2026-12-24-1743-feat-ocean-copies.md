# Copy Ocean's data every 15 minutes and give its databases a version

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 17:43 UTC
- agent: claude (Claude Opus 5.6)
- type: feature
- area: ocean-os ocean-store, ocean-daemon, ocean-memory, ocean-longhouse
- validation: on Linux, `cargo clippy` and `cargo test --locked` for ocean-store, ocean-memory, ocean-longhouse, ocean-agent and ocean-daemon, `cargo test --locked` for ocean-cli and ocean-tui, `cargo check --locked --workspace` and `cargo xtask docs-check`; on macOS, the tests of the copies.

Nothing copied Ocean's data, so one mistake or a failed update could cost every chat. The daemon now makes a copy every 15 minutes if something changed, and `ocean-daemon --copy-now` makes one at once, for example before an update. A copy holds chats, agents, saved output, room files, the databases and four settings files, gzipped in one private folder per copy, with a list of sizes and SHA-256. A file that did not change is a hard link to the copy before, a database is backed up by SQLite and checked, and `observatory.db` is copied once a day. Copies stay for two hours, then hourly for a day and daily for 14 days. A folder on another disk can get one tar file a day, without the keys of shared rooms; this is off until `[copies] second_disk` is set. `rooms.db`, `memory.sqlite` and `titles.db` have `user_version` 1, and the daemon does not start on a higher one. `/health` names failures in `problems`, and the file routes refuse the state folder. A test with a real daemon copies its data in the middle of a turn, deletes the data, puts the copy back by the steps in `docs/OPERATIONS.md` and sees the turn finish. With 766 MB of invented data the first copy took 220 MB and two weeks of copies 1.6 GB; a round without changes took 0.05 seconds and wrote nothing. Files that conventionally hold logins are left out of an agent's folder only: a first version also skipped the chats of a project whose folder is called like one, such as `shop.env`.
