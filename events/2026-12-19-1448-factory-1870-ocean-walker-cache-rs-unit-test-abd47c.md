# Walker cache parallel_for_each_init and config getter tests (#1870)

worktree: factory/1870-ocean-walker-cache-rs-unit-test-abd47c
date: 2026-12-19
time: 14:48 UTC
agent: glm-rt (claude sonnet)
type: test
area: Ocean OS / ocean-walker

Added four in-module tests to ocean-walker/src/cache.rs (test-only, no
production change): below PARALLEL_MIN_FILES parallel_for_each_init calls
init exactly once and visits every item in order through one shared state;
the serial path returns the first Err and skips later items; at/above the
threshold every item is visited exactly once (AtomicUsize per item) whether
the pool or serial fallback runs; and cache_ttl_ms/empty_recheck_ms/
max_cache_entries equal the env_uint-clamped value for their exact
(name, default, min, max) parameters without mutating the environment.

Validation: `cargo test -p ocean-walker cache` — 28 lib tests passed,
0 failed, including the four new tests; rustfmt --check clean on cache.rs;
`cargo clippy -p ocean-walker --all-targets -- -D warnings` clean.
