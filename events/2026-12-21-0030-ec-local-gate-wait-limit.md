time: 2026-12-21 00:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: feature + test
area: Ocean OS provider protocol (local model routes)

Opt-in `OCEAN_LOCAL_GATE_WAIT_SECS` caps how long a turn waits for a local
model slot and then fails with "local model <id> is busy: no free slot after
Ns". Unset keeps the wait bounded only by the round timeout (default
unchanged). Meant for spoken or interactive seats, where a quick, plain busy
answer beats a long silent wait.

Validation: unit test (pending admit with a 50ms limit returns the busy error;
admitted or unlimited passes through). `cargo test -p ocean-protocol` all pass;
clippy clean on the lib and contention tests; docs-check PASS.
