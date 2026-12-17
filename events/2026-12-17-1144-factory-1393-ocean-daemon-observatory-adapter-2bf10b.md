# Cover Observatory reroute classification (#1393)

- worktree: factory/1393-ocean-daemon-observatory-adapter-2bf10b
- date: 2026-12-17
- time: 11:44 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test -p ocean-daemon observatory_adapter::tests` — 13 passed, 0 failed

Added a table-driven test for all four reroute codes, both timeout and
failure spellings, case-insensitivity, and degraded-before-timeout-before-failure
precedence. Kept the existing event redaction test and production code unchanged.
