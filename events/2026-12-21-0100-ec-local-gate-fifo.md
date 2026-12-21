time: 2026-12-21 01:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

The host-wide local-model gate now admits waiters first come first served.
Before, waiters polled every 50ms, so a process that freed its slot and asked
again at once (an agent loop) could keep the slot while another seat's turn
(for example a voice turn) waited. Each waiter now holds a locked ticket file
named by arrival time; only the oldest live tickets may take a slot. Tickets
are locked before they are renamed into line, and a ticket whose lock is free
(its waiter died) is removed.

Validation: new unit test with a holder that re-asks 40 times in a row. Before:
the waiter starved 412ms and 576ms in 2 of 3 runs (300ms bound). After: waits of
21-45ms in 5 of 5 runs against a 150ms bound. New unit test: a dead waiter's
ticket does not block and is cleaned up, with no ticket files left behind.
`cargo test -p ocean-protocol` all pass (328 unit + integration, including the
4-process contention test 4/4); clippy clean; docs-check PASS.
Limit: polling interval 20ms per waiter; a slot can sit idle up to that long.
