# Factor bounded web fetch capture (#742)

- date: 2026-12-11
- time: 20:51 UTC
- agent: codex-rt (codex)
- worktree: factory/742-factor-bounded-fetch-capture-wit-8d2d8c
- type: refactor
- area: platform/ocean-os/crates/ocean-runtime

Separate destination-specific client setup from bounded decoded-body capture.
The compatibility API retains the caller's URL spelling, and the runtime tool
selects Legacy explicitly. Existing redirect rules, capture limits and
complete-only artifact publication carry forward.

Validation: loopback and fixture DNS web fetch tests, `cargo xtask docs-check`,
scoped rustfmt and `git diff --check`.
