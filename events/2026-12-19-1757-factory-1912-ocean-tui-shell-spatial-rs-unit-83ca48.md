# Test the spatial camera eye and basis

- worktree: factory/1912-ocean-tui-shell-spatial-rs-unit-83ca48
- date: 2026-12-19
- time: 17:57 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol) on erics-machine
- type: test
- area: ocean-tui (#1912)
- validation: `cargo test -p ocean-tui spatial::` passed all 10 tests; targeted rustfmt check passed.

The new tests pin the default eye distance, target-relative translation, the basis geometry and forward direction, and the finite X-axis fallback at `phi = 0`.
