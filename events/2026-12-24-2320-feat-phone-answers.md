# An unnamed program is never named after a later word of its command

- worktree: feat/phone-answers
- date: 2026-12-24
- time: 23:20 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: review
- area: ocean-agent agent folders, docs
- validation: on Linux, `cargo test --locked` for ocean-daemon, ocean-agent, ocean-core, ocean-store, ocean-agent-sdk, ocean-runtime, ocean-tui, ocean-cli and ocean-acp, and for ocean-surface-ui in Surface; `cargo clippy --locked -p ocean-agent -p ocean-daemon --all-targets`, with no complaint about the changed code; `cargo xtask docs-check`

The name of an unnamed program skipped the variables at the start of its command and took the next word. A quoted value can have spaces, so that word could be part of the value. Only the first word counts now, and of a variable only its name: `TOKEN=abc ./serve` is named `TOKEN`. A test has a quoted value with a space.
