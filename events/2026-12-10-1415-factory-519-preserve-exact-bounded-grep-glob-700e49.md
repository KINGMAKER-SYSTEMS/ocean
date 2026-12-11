# Preserve exact bounded filesystem results

- date: 2026-12-10
- time: 14:15 UTC
- worktree: factory/519-preserve-exact-bounded-grep-glob-700e49
- agent: codex-rt (codex)
- type: fix
- area: ocean-runtime grep, glob, ls, artifact recovery

## Change

Bound previews by records and bytes, count real overflow including the last
grep file, and return 1-based record windows and continuation offsets. The
registered producers retain exact ordered rows from the same traversal,
including unclipped grep lines, using the session artifact quota. Publish
only full captures; report incomplete walks and capture or sorting quota
failures explicitly. Preserve ignore/literal fallback, glob path handling,
and directory-first listing order. Share cooperative cancellation and walk
deadlines across the three producers.

## Validation

- cargo test --locked -p ocean-runtime --lib tools::grep: 3 passed.
- cargo test --locked -p ocean-runtime --lib tools::glob_tool: 4 passed.
- cargo test --locked -p ocean-runtime --lib tools::ls: 2 passed.
- cargo test --locked -p ocean-runtime --test artifact_spill_wiring filesystem_record_windows: 2 passed.
- cargo clippy --locked --no-deps -p ocean-runtime --lib --test artifact_spill_wiring: passed.
- Changed-file rustfmt and git diff checks passed; workspace format check has unrelated pre-existing differences.

No dependency or workflow changes.
