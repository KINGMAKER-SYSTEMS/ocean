# Room markdown link safety tests (#1173)

- worktree: factory/1173-ocean-surface-ui-room-markdown-r-fe82cd
- date: 2026-12-16
- time: 02:52 UTC
- agent: codex-rt (codex) on rt-server-2
- type: tests
- area: ocean-surface-ui room markdown

Added direct tests for URL schemes, authorities, host labels, percent-encoded
controls and spaces, and autolink boundaries. Runtime behavior is unchanged.

Validation in apps/ocean-surface passed with
`cargo test --locked -p ocean-surface-ui room_markdown::tests` and
`rustfmt --edition 2021 --check crates/ocean-surface-ui/src/room_markdown.rs`.
