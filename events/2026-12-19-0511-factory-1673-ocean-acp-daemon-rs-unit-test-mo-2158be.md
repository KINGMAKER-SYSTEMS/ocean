# Cover ModelInfo::display_name in ocean-acp (#1673)

- worktree: factory/1673-ocean-acp-daemon-rs-unit-test-mo-2158be
- date: 2026-12-19
- time: 05:11 UTC
- agent: codex-rt (codex) on rt-server-1
- type: test
- area: platform/ocean-os/crates/ocean-acp/src/daemon.rs

Added two unit tests for label preference, ID fallback, provider suffixes,
and case-insensitive provider detection across five picker names.

Validation from platform/ocean-os: `cargo test -p ocean-acp display_name`
passed both tests in each target. The daemon.rs rustfmt check passed.
