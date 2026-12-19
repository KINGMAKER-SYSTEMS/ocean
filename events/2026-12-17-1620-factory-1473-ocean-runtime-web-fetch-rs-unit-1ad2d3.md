# Unit-test web-fetch arXiv IDs and HTML entities (#1473)

- worktree: factory/1473-ocean-runtime-web-fetch-rs-unit-1ad2d3
- date: 2026-12-17
- time: 16:20 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-runtime
- validation: `cargo test -p ocean-runtime web_fetch` (34 passed),
  `cargo clippy --locked -p ocean-runtime --tests` passed, and
  `rustfmt --check --edition 2021` passed on `web_fetch.rs`.

Added direct tests for modern and legacy arXiv IDs, malformed IDs, and
all supported HTML entities, including the single-pass `&amp;lt;` case.
No production code changed.
