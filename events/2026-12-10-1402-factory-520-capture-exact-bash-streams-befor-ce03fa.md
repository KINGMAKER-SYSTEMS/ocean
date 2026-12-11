# Capture exact Bash streams before bounded previews

- date: 2026-12-10
- time: 14:02 UTC
- worktree: factory/520-capture-exact-bash-streams-befor-ce03fa
- agent: codex-rt (codex)
- type: fix
- area: ocean-runtime Bash capture, artifacts, output economy

## Change

Drain both pipes concurrently, count bytes through EOF even when retention
quota is exceeded, and distinguish read failures from process exit. Bound
combined previews below the transcript cap; publish separate exact byte
artifacts only for completed captures whose store publication succeeds.
Record byte ranges, totals, offsets and recovery per stream. Preserve the
separate login-PATH probe cap, permission gate, process-group cleanup and
small complete UTF-8 minimization path.

## Validation

- cargo test --locked -p ocean-runtime --test tools_smoke bash: 6 passed.
- cargo test --locked -p ocean-runtime --lib tools::bash::tests: 1 passed.
- cargo test --locked -p ocean-runtime --lib output_economy: 11 passed.
- cargo test --locked -p ocean-runtime --test artifact_spill_wiring bash: 3 passed.
- cargo test --locked -p ocean-runtime --test m2b_command_minimization: 1 passed.
- cargo clippy --locked --no-deps -p ocean-runtime --lib --test tools_smoke --test artifact_spill_wiring --test m2b_command_minimization: passed with two existing grep warnings.
- Changed-file rustfmt check and git diff check passed; workspace format check has pre-existing unrelated differences.

No dependency or workflow changes.
