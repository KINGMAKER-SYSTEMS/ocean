# Add choice keyboard answering in ocean-tui

- worktree: factory/2364-add-choice-keyboard-answering-se-a8557d
- date: 2026-12-23
- time: 07:47 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast)
- type: feature
- area: ocean-os ocean-tui shell chat (#2364, part of #2352)
- validation: `cargo fmt -p ocean-tui -- --check`; `cargo test --locked -p ocean-tui --bin ocean-tui -- choice_ confirm_` (30 passed); `cargo xtask docs-check` PASS.

Pending `choice` cards answer from the keyboard. Digits, arrows, Space, and Enter post `choice_response` to `/v1/component/event`. A failed free-text post restores the composer draft. The card collapses to a green `→ <label>` line only after the daemon accepts the answer.
