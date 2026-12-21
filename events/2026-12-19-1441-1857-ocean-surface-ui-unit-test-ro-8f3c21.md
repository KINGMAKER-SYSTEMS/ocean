# Surface room markdown helper tests (#1857)

- worktree: factory/1857-ocean-surface-ui-unit-test-room-ad4a02
- date: 2026-12-19
- time: 14:41 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui

Added a direct unit test for the mention-token character set `is_mention_char` (ASCII alphanumeric plus `_`, `.`, `-`; rejects `@`, space, `*`, `é`) and extended the `mention_start_boundary` test with the digit case `Some('5')`.

Validation: `cargo test -p ocean-surface-ui room_markdown::` passed. rustfmt check on room_markdown.rs passed.
