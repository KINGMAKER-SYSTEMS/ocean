time: 2026-12-21 00:15 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

The local-model gate now spans processes. A host that runs one daemon per seat
has several daemons on the same local model; each process's own gate could not
see the others, so the server still queued silently and requests were re-sent.
Each gated request now also takes one of N `flock` slot files per
(base URL, model) in `OCEAN_LOCAL_GATE_DIR` (default: `ocean-model-gate` under
the temp dir). The kernel frees a crashed holder's slot; an unusable directory
logs a warning and falls back to the per-process gate.

Validation: new `tests/local_contention_processes.rs` spawns 4 separate child
processes, one turn each, at a one-slot stub (stall 1s). Before (with the
per-process gate): 2/4 replies, 8 requests, twice. After: 4/4 replies,
4 requests, four runs. Unit tests cover slot hold, per-model and per-count
slots, cancel while waiting, release on drop, unusable directory, and a fixed
lock-name hash. `cargo test -p ocean-protocol` all pass; clippy clean on the
lib and both contention tests; `cargo xtask docs-check` PASS.
Limits: Unix only (other platforms keep the per-process gate); waiting is
polled every 50ms and not first-come-first-served across processes; daemons
with different temp dirs do not share slots unless `OCEAN_LOCAL_GATE_DIR` is
set to one path. Not run against a real local model.
