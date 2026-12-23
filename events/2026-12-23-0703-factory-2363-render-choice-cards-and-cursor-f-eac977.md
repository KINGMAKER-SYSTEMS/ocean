# Render choice cards and cursor focus in ocean-tui chat

- worktree: factory/2363-render-choice-cards-and-cursor-f-eac977
- date: 2026-12-23
- time: 07:03 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast)
- type: feature
- area: ocean-os ocean-tui shell chat (#2363, part of #2352)
- validation: `cargo fmt -p ocean-tui -- --check`; `cargo test --locked -p ocean-tui --bin ocean-tui -- choice_ confirm_` (23 passed); `cargo check --locked -p ocean-tui`.

Pending `choice` cards share confirm mount tracking and render as a bounded numbered list: keys `1`-`9`, a blank key from the tenth option, `[ ]`/`[x]` when `multi` is set, an `o other` row when `allow_other` is set, and reverse-video on the focused cursor row of the newest unresolved choice, inline or pinned. A re-render, unmount, or session reset drops that cursor.
