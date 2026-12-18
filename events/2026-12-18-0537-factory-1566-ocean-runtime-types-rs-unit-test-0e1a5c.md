# Runtime types.rs: unit-test `file_mutated` and `next_mutation_id`

- worktree: factory/1566-ocean-runtime-types-rs-unit-test-0e1a5c (off main 8f8ddb4e)
- date/time: 2026-12-18 05:37 UTC
- agent: glm-rt (Claude Code sonnet, factory run ocean-1566-0e1a5c)
- type: test
- area: platform/ocean-os/crates/ocean-runtime/src/types.rs

- Issue #1566: `next_mutation_id` and `file_mutated` had no direct test coverage. Added three
  tests to the existing `#[cfg(test)]` module: `next_mutation_id_strictly_increases` (two
  consecutive mints strictly increase), `file_mutation_effect_copies_path_and_mints_distinct_ids`
  (both calls return `FileMutation` with the input path and distinct ids), and
  `mutation_ids_minted_across_threads_are_all_distinct` (4 threads × 64 mints, sort+dedup keeps
  all 256). All assertions are relative — no absolute counter values, since the process-wide
  atomic is shared with other tests. Test-only; no production code touched.
- Validation (maj, macOS, cargo): `cargo test --locked -p ocean-runtime mutation`
  → 5 passed, 0 failed (3 new + 2 pre-existing matches); `cargo fmt -p ocean-runtime -- --check`
  clean; `cargo clippy --locked -p ocean-runtime --tests` no new warnings.
