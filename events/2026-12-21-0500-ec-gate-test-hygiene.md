time: 2026-12-21 05:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: test
area: Ocean OS provider protocol (local model gate tests)

Test hygiene for the host-wide local model gate:
- Tests no longer lock files in the host's real gate directory, which live
  daemons on the same machine may share. `local_contention.rs` sets a private
  `OCEAN_LOCAL_GATE_DIR` and removes it; the library's unit tests default to a
  per-process directory under `cfg(test)`. Before: each full run left ~4 new
  lock files there (76 had piled up); after: 0 new files (checked by mtime).
- Child processes in `local_contention_processes.rs` are `kill_on_drop`, so a
  failed or timed-out parent leaves none behind.
- The fairness test counts the busy holder's turns while a turn waits instead
  of timing the wait, so machine load cannot fail it. 10/10 runs: 0 holder
  turns. With the FIFO check disabled on purpose it fails (4 holder turns),
  so it still catches starvation.
`cargo test -p ocean-protocol` all pass; clippy clean; docs-check PASS;
`cargo check -p ocean-daemon` rc 0.
