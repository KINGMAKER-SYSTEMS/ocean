# ocean-tui shell/diff.rs: unit-test word_segments (#1529)

- worktree: factory/1529-ocean-tui-shell-diff-rs-unit-tes-cef8e7
- date: 2026-12-17
- time: 23:22 UTC
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui word_segments` from
  platform/ocean-os: 3 passed, 0 failed (new tests
  `shell::diff::tests::word_segments_identical_pair_is_none`,
  `word_segments_dissimilar_pair_is_none`, and
  `word_segments_one_word_change_flags_only_that_word`);
  `rustfmt --edition 2021 --check` on the changed file clean.

Test-only change: three direct unit tests for the private
`word_segments` helper in `crates/ocean-tui/src/shell/diff.rs`, which
previously had no direct coverage of its None cases or segment output.
Identical inputs (including empty) return None; a pair with no shared
words falls below WORD_SIMILARITY_FLOOR and returns None; the one-word
change `"let x = 1;"` → `"let x = 2;"` returns Some where each side's
changed runs are exactly the replaced token (`"1;"` / `"2;"`, since
similar's word mode splits on whitespace only), the shared prefix stays
unflagged, and concatenating each side's segment text reproduces the
original del/add strings. No production code changed.
