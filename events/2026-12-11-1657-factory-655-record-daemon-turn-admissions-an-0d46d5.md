# #655 — Durable daemon turn admissions and terminal cleanup

- date: 2026-12-11, time: 16:57 UTC
- agent: codex-rt (codex), host: rt-server-1
- worktree: factory/655-record-daemon-turn-admissions-an-0d46d5
- type: fix, area: Ocean daemon and agent session lifecycle

Ordinary, legacy, and Room turns persist admission under the session operation lease. Abandoned turns reacquire the lease to settle their own unfinished request marker. Legacy timeout and Room cancellation also record a durable outcome.

Validation: 16 focused daemon binary tests passed across admission, preparation order, guard/drop, Room cancellation and authority. Locked daemon test compilation, Clippy, scoped rustfmt, and diff checks passed.
