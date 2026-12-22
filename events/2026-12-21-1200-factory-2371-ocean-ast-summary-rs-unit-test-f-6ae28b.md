# ocean-ast summary.rs: test flush_groupable_run guards

- worktree: factory/2371-ocean-ast-summary-rs-unit-test-f-6ae28b
- date: 2026-12-21
- time: 12:00 CST
- agent: claude (claude-haiku-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-ast/src/summary.rs tests (#2371)
- validation: `cargo test --locked -p ocean-ast summary::tests` passes (54 passed). Added three tests: a single `use` line is never folded as imports, a two-line import run below `min_body_lines: 4` stays Kept, and a four-line import run at the default threshold folds to `… 2 lines elided (imports) …` with Kept text byte-identical to source. No logic change.

FACTORY-FOLLOWUP: none.
