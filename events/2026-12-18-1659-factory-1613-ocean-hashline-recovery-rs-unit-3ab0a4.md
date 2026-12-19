# ocean-hashline recovery.rs: unit-test apply_to_snapshot and replay_session_chain

- worktree: factory/1613-ocean-hashline-recovery-rs-unit-3ab0a4 (off origin/main e83d9e75)
- date/time: 2026-12-18 16:59 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-hashline/src/recovery.rs

- Added eight tests to `recovery.rs`'s `#[cfg(test)]` module plus `numbered_lines`/`swap` fixture helpers, the first to call the two recovery strategies directly (test-only, no production change):
  - `apply_to_snapshot_transplants_a_hunk_around_external_changes`: a swap of snapshot line 6 lands on current text whose lines 1 and 11 changed externally (both outside the hunk's 3-line context), and both external writes survive the transplant.
  - `apply_to_snapshot_refuses_a_no_op_edit`: a swap that leaves the snapshot byte-identical returns `None` (no diff to transplant).
  - `apply_to_snapshot_refuses_when_the_hunk_context_is_absent_from_current`: an external write inside the hunk removes the context block from current; returns `None`.
  - `apply_to_snapshot_refuses_an_ambiguous_hunk_match`: a duplicated context block makes the zero-fuzz match appear twice; returns `None` instead of sliding onto a distant copy.
  - `replay_session_chain_applies_ops_when_anchored_rows_are_identical`: a swap plus a `Post` insert replay onto current (an unanchored row differs) produce the merged text.
  - `replay_session_chain_refuses_when_line_counts_differ`: current grown by one line and current short by one line are both refused before any anchor check.
  - `replay_session_chain_refuses_when_an_anchored_row_differs`: equal line counts but the swap's anchor row was rewritten; returns `None`.
  - `replay_session_chain_refuses_an_anchor_past_eof`: a `Del` span running past EOF and a `Pre` insert anchor past EOF both return `None`.
- Updated the recovery coverage note in `platform/ocean-os/crates/AGENTS.md`.
- Validation:
  - `cargo fmt --manifest-path platform/ocean-os/Cargo.toml -p ocean-hashline -- --check`: clean
  - `cargo test --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-hashline recovery`: 17 passed in `recovery::tests` (8 new), 5 recovery integration tests passed
  - `cargo test --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-hashline`: 100 unit + 52 integration passed, 0 failed
  - `cargo clippy --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-hashline --lib --tests -- -D warnings`: clean
