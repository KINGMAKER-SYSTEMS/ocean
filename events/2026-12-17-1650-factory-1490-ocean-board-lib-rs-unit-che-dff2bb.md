# Unit-test check_text and note_column in ocean-board lib.rs (#1490)

- worktree: factory/1490-ocean-board-lib-rs-unit-test-che-dff2bb
- date: 2026-12-17
- time: 16:50 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-board
- validation: `cargo test --locked -p ocean-board check_text` (2 passed)
  and `cargo test --locked -p ocean-board note_column` (2 passed), run from
  platform/ocean-os; full crate `cargo test --locked -p ocean-board`
  (23 unit + 4 fixture passed); `cargo fmt --check -p ocean-board` clean;
  `cargo clippy --locked -p ocean-board --tests` exits 0.

Added four tests to the existing `#[cfg(test)]` module of
`ocean-board/src/lib.rs`, calling the two helpers directly.
`check_text_rejects_blank_values_with_the_callers_error` feeds "", "   "
and "\n\t" and expects the caller-supplied error (EmptyTitle and
EmptyColumn). `check_text_enforces_the_char_limit_not_the_byte_limit`
accepts exactly MAX_TITLE_CHARS chars, rejects one more with
TooLong { field: "title", max: MAX_TITLE_CHARS }, and accepts a
MAX_TITLE_CHARS-char all-multibyte title that a byte count would reject.
`note_column_ignores_every_default_column` folds each DEFAULT_COLUMNS
entry into an empty set; `note_column_records_each_extra_column_once`
inserts "blocked" twice for a single entry and records the differently
cased "Done" as an extra. No production lines changed.
