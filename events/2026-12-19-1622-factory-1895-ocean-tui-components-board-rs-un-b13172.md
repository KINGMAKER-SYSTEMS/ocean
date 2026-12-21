# ocean-tui board has_open_input Esc contract test (#1895)

- worktree: factory/1895-ocean-tui-components-board-rs-un-b13172
- date: 2026-12-19
- time: 16:22 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui/src/shell/components/board.rs

Added a unit test in the board component's `mod tests` covering
`BoardComponent::has_open_input`: a begun-and-hydrated board starts with no
open input, 'n' on an open column opens the one-line input, and Esc cancels
it without emitting an action, leaving the board surface intact.

Validation: `cargo test -p ocean-tui components::board` passed (11 tests,
including the new `has_open_input_opens_on_n_and_closes_on_esc`);
`cargo fmt -p ocean-tui -- --check` clean.
