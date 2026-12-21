time: 2026-12-21 05:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/a6-timing-harness (local branch, not pushed)
type: test
area: Ocean OS provider protocol (local model timing probe)

Opt-in timing probe for real local model servers, so the defaults for
`OCEAN_LOCAL_FIRST_TOKEN_SECS`, `OCEAN_PROVIDER_STALL_SECS` and
`OCEAN_LOCAL_PARALLEL` can be chosen from measured numbers:
- `crates/ocean-protocol/tests/local_timing_probe.rs`: `#[ignore]`d
  `probe_real_local_model` (env `OCEAN_TIMING_*`) runs cold, warm and N
  concurrent requests through `OpenAiProvider`, and prints a TSV of time to
  headers, first token, total, chunks and output tokens, a serialized yes/no
  verdict and the unload command. Refuses https and named hosts.
- Not run against any real server (the Studio was loaded). Checked against a
  stub: parallel stub -> "serialized no", one-slot stub -> "serialized yes";
  first token >= the stub's 400ms prefill on every row.
- How to run: docs/OPERATIONS.md, after the first-token paragraph.
`cargo test -p ocean-protocol --test local_timing_probe` 2 pass, 1 ignored;
clippy -D warnings clean; fmt clean.
