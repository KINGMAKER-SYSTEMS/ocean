# Unit-test npm() passthrough rules directly in ocean-minimizer

- worktree: factory/2435-ocean-minimizer-filters-rs-unit-2f2576
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-minimizer filters (#2435)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-minimizer npm` (11 passed); `cargo fmt -p ocean-minimizer`.

Added tests in `filters.rs` that call `npm()` directly: no subcommand and `run build` are unsupported, `--json`/`--parseable` are machine passthrough, `--foreground-scripts` is ExplicitRawMode, and a successful `install` drops the funding lines.
