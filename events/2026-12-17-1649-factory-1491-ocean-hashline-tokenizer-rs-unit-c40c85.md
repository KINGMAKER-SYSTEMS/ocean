# Unit-test scan_number and scan_range_sep in ocean-hashline tokenizer.rs (#1491)

- worktree: factory/1491-ocean-hashline-tokenizer-rs-unit-c40c85
- date: 2026-12-17
- time: 16:49 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-hashline
- validation: `cargo test --locked -p ocean-hashline scan_number`
  (2 passed) and `cargo test --locked -p ocean-hashline scan_range_sep`
  (1 passed), run from platform/ocean-os; `cargo fmt --check -p
  ocean-hashline` clean; `cargo clippy --locked -p ocean-hashline --lib
  -- -D warnings` exits 0.

Added `scan_number_skips_whitespace_and_returns_the_remainder`,
`scan_number_rejects_zero_and_malformed_input`, and
`scan_range_sep_consumes_each_form_and_rejects_plain_text` to the
existing `mod tests` of `ocean-hashline/src/tokenizer.rs`, calling
`scan_number` and `scan_range_sep` directly: "12abc" parses to
(12, "abc") and "  7" to (7, ""); zero ("0", "00"), empty, non-digit,
signed ("-3") and overflowing ("99999999999999999999999") inputs
return None rather than panicking; each separator form (".=", "..",
"-", leading whitespace) consumes only itself and yields the rest,
while plain text ("x") yields None. No production lines changed.
