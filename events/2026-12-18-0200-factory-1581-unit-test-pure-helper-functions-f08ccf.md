# Unit-test pure helper functions in ocean-tui (#1581)

- worktree: factory/1581-unit-test-pure-helper-functions-f08ccf
- date: 2026-12-18
- time: 02:00 EST
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5) (factory run ocean-1581-f08ccf, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test -p ocean-tui --bin ocean-tui -- <new test names>` from
  platform/ocean-os; `rustfmt --check --edition 2021` on each modified file.

Test-only: direct unit tests for `ok_or_payload_error`, `link_mask_color`,
`depth_prefix`, `replace_rows`, `word_segments`, `sort_by_summary`, `gib` and
`microphone_error` (macOS-gated, like the function). No production edits.
