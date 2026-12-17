# Unit-test summarize_title in ocean-call task_detector.rs (#1445)

- worktree: factory/1445-ocean-call-task-detector-rs-unit-d7b2db
- date: 2026-12-17
- time: 14:37 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test --locked -p ocean-call task_detector` (16 passed,
  8 new), run from platform/ocean-os; `cargo fmt --check -p ocean-call` clean;
  `cargo clippy --locked -p ocean-call --lib -- -D warnings` clean.

Added eight unit tests to the `#[cfg(test)]` module of
`ocean-call/src/task_detector.rs`, calling `summarize_title` directly: cut at
the first '.' ("Send the deck. Then call." → "Send the deck."), at the first
'?' ("Ready? yes" → "Ready?") and at the first '!'; no terminator keeps the
whole trimmed text; leading/trailing whitespace around the first sentence is
trimmed; exactly 80 chars pass through unchanged; 81 chars truncate to 79
chars + "…" (80 total); and 100 multibyte chars ("é" and "😀") truncate to 80
chars ending in "…" without a char-boundary panic. No production lines
changed.
