# ocean-gui shell/commands.rs ranking helper unit tests (#1321)

- worktree: factory/1321-ocean-gui-shell-commands-rs-unit-dee488
- date: 2026-12-16
- time: 18:11 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1321-dee488)
- type: tests
- area: apps/ocean-surface/crates/ocean-gui/src/shell/commands.rs

Added direct unit tests for normalize_query (whitespace strip, ASCII and
non-ASCII lowercasing), command_rank (prefix, acronym, substring, subsequence
tiers and no match) and subsequence_score (in-order, out-of-order/missing,
empty query). No production code changed.

Validation: `cargo test -p ocean-gui shell::commands::` could not build here
(gpui needs the Metal shader compiler, absent on this host); the module, which
has no external dependencies, was compiled with `rustc --test` and all 12 tests
passed; rustfmt --check clean. CI runs the cargo command.
