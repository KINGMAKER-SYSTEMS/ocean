# Track overlapping FLOW tools (#706)

- date: 2026-12-11
- time: 06:11 UTC
- worktree: factory/706-track-overlapping-flow-tools-by-312844
- agent: codex (codex)
- type: fix
- area: ocean-tui workflow graph

Track live FLOW tool calls by correlation ID, keep the newest outstanding call
visible, retain the legacy no-ID fallback, and clear live tool and permission
state when execution finishes. Add focused regressions for overlapping calls,
completion ordering, replay behavior, legacy events, and terminal clearing.

## Validation

From `platform/ocean-os` with the factory Cargo directories:

- `cargo test --locked -p ocean-tui --bin ocean-tui shell::workflow_graph::tests`: 8 passed, 0 failed.
- `cargo test --locked -p ocean-tui --bin ocean-tui shell::flow_panel::tests`: 9 passed, 0 failed.
- `cargo check --locked -p ocean-tui`: passed with one pre-existing `ocean-oauth` warning.
- `cargo build --locked -p ocean-tui --release`: passed with the same pre-existing warning.
- `rustfmt --edition 2021 --check crates/ocean-tui/src/shell/workflow_graph.rs crates/ocean-tui/src/shell/flow_panel.rs`: passed.
