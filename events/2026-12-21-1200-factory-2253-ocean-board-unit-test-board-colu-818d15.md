# Unit-test Board::column and Board::closed ordering

- worktree: factory/2253-ocean-board-unit-test-board-colu-818d15
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-board tests (#2253)
- validation: `cargo test --locked -p ocean-board --test board_column_order`; `cargo fmt -p ocean-board --check`.

Adds tests/board_column_order.rs asserting exact card-id order for Board::column and Board::closed (created_at, id tie-break, Confirmed before Pending) and that closed cards are excluded from column.
