# Unit-test compile_globs limits and path_output_saturated in ocean-search (#1431)

- worktree: factory/1431-ocean-search-unit-test-compile-g-7db047
- date: 2026-12-17
- time: 13:34 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-search
- validation: `cargo test --locked -p ocean-search --lib compile_globs` (4 passed) and
  `cargo test --locked -p ocean-search --lib path_output_saturated` (4 passed), run from
  platform/ocean-os; `cargo clippy --locked -p ocean-search --all-targets -- -D warnings` clean;
  full `cargo test --locked -p ocean-search --lib` passes 14 tests.

Added eight unit tests to the `#[cfg(test)]` module of `ocean-search/src/lib.rs`. For
`compile_globs`: exactly `max_globs` globs accepted, `max_globs + 1` rejected with
`InvalidRequest("glob count limit exceeded")`, total bytes exactly at `max_glob_bytes`
accepted and above it rejected with `InvalidRequest("glob byte limit exceeded")`, and no
globs returning `Ok(None)`. For `path_output_saturated`: each of the three triggers
(units, reported files, result text bytes) fires at its boundary and stays quiet one below,
and the result-text-bytes trigger is ignored in `Count` and `FilesWithMatches` modes while
firing in `Content` mode. No production lines changed; the crate devlog's `--lib` coverage
bullet now lists the new areas.
