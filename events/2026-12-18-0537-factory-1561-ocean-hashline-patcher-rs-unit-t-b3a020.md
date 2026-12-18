# ocean-hashline patcher.rs: unit-test apply_ops (EOF bound check before lowering, basic ops)

- worktree: factory/1561-ocean-hashline-patcher-rs-unit-t-b3a020 (off origin/main 8f8ddb4e)
- date/time: 2026-12-18 05:37 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-hashline/src/patcher.rs

- Added five tests to `patcher.rs`'s `#[cfg(test)]` module, the first to call `apply_ops` directly:
  - `apply_ops_rejects_range_ops_ending_past_eof`: a `Del`/`Swap` range whose end runs past EOF returns `ApplyError::LineOutOfBounds { line: <end>, file_lines }` with the exact counts (phantom sentinel included).
  - `apply_ops_rejects_a_huge_range_before_lowering_it`: `DEL 1.=usize::MAX` returns `LineOutOfBounds` instantly, pinning the pre-`lower_ops` guard against unbounded edit-list allocation.
  - `apply_ops_rejects_inserts_anchored_past_eof`: `INS.PRE`/`INS.POST` anchors past EOF are rejected with the anchor line.
  - `apply_ops_applies_a_valid_swap_delete_and_head_tail_inserts`: happy-path swap, delete, head insert, tail insert each produce the expected text.
  - `apply_ops_applies_mixed_ops_in_one_pass`: all four op kinds in one call apply in order.
- Updated the `ocean-hashline` row's coverage note in `platform/ocean-os/crates/AGENTS.md`.
- Validation:
  - `cargo fmt -p ocean-hashline`: clean
  - `cargo test --locked -p ocean-hashline patcher::tests`: 11 passed (5 new)
  - `cargo test --locked -p ocean-hashline`: 52 passed, 0 failed
  - `cargo clippy --locked -p ocean-hashline --lib -- -D warnings`: clean
