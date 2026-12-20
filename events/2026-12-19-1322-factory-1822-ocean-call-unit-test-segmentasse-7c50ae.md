# Cover ocean-call segment state through the public API

worktree: factory/1822-ocean-call-unit-test-segmentasse-7c50ae
date: 2026-12-19
time: 13:22 UTC
agent: codex-rt (codex)
type: test
area: platform/ocean-os/crates/ocean-call

Added regression tests for interim deduplication and reset, whitespace filtering, and pending finals across the silence deadline (#1822).

Validation: cargo test -p ocean-call --test segment_state passed all three tests with default features. The new file passed rustfmt --check.
