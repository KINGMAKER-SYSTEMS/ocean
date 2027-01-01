time:      [11:00] [12-31-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2821-docs-still-call-ocean-memory-min-a1ce52
type:      [docs]
area:      [platform/ocean-os/docs]

The memory wishlist §7 status line and the OMP port map no longer call `ocean-memory`, minimizer M2 or BM25 recall unbuilt. The wishlist now points to `crates/ocean-memory` and its `bm25()` recall. The port map's W0 and W3 rows, the CT01 and M2 correction bullets, the `ocean-minimizer` row, the pi-shell note, the next-sequence item and the wave 3 disposition name `command_output_minimization`, `OCEAN_COMMAND_MINIMIZATION` and the M2b test. `reflect` stays open. Validation: docs only; each claim checked against `crates/ocean-memory/src/notes.rs`, `crates/ocean-agent/src/harness_profile.rs`, `crates/ocean-runtime/tests/m2b_command_minimization.rs` and `ROADMAP.md`; `git diff --check` clean.
