# Hashline no-op loop guard unit tests

- date: 2026-12-13
- time: 01:00 UTC
- worktree: factory/903-unit-test-ocean-hashline-nooploo-3731f5
- agent: ocean (qwen4-uncensored:35b-a3b-q4km@studio-fast)
- type: test
- area: platform/ocean-os (ocean-hashline guard.rs)

`guard.rs` had no test coverage for the no-op loop guard before this run.
This branch's commit adds a `#[cfg(test)] mod tests` that exercises `NoopLoopGuard::observe_noop` with
hand-built guards (no filesystem, no hashline parsing): the `max_repeats` clamp
to 1 on a zero argument, tripping after exactly `max_repeats` identical no-op
edits, a different patch resetting the per-path counter, per-path
independence, `reset` clearing state (and no-op'ing on an unknown path),
`NoopLoopError`'s Display naming the path and repeat count, `total_bytes`
summing retained path + 4-hex fingerprint bytes, and `Default` matching
`DEFAULT_MAX_NOOP_REPEATS`.

Verified with `cargo test -p ocean-hashline guard::` (8 new tests pass) and
`cargo fmt -p ocean-hashline -- --check`; `cargo clippy -p ocean-hashline
--all-targets` reports only pre-existing warnings outside guard.rs.

Remaining gaps: none of the loop-escalation wiring in the runtime caller is
covered here; this is unit-level only.