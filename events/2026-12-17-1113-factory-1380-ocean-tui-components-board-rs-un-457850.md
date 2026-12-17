# Cover Kanban board selection and moves (#1380)

- worktree: factory/1380-ocean-tui-components-board-rs-un-457850
- date: 2026-12-17
- time: 11:13 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui shell::components::board::tests`

Added board component tests for conditional closed-column visibility, move
refusal for archived cards, edge and same-column no-ops, the encoded one-step
move, and clamping both selection indices after the closed column disappears.
No production code changed.
