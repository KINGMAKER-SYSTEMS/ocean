# ocean-surface-ui observatory/inspector.rs: unit-test truth_label and format_duration (#1326)

- worktree: factory/1326-ocean-surface-ui-observatory-ins-450b08
- date: 2026-12-16
- time: 23:32 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1326-450b08)
- type: tests
- area: apps/ocean-surface/crates/ocean-surface-ui/src/observatory/inspector.rs

Added direct unit tests in the existing `mod tests` for the pure helpers.
truth_label_names_each_provenance covers HostObserved -> "host observed",
ExtensionAttested -> "extension reported" and Derived -> "derived".
format_duration_renders_milliseconds_below_one_second covers 0 -> "0 ms" and
999 -> "999 ms"; format_duration_renders_seconds_at_or_above_one_second covers
1_000 -> "1.0 s", 1_049 -> "1.0 s", 61_000 -> "61.0 s" and 1_250, which Rust's
`{:.1}` rounds half-to-even to the actual value "1.2 s" (noted in a test
comment); format_duration_does_not_panic_on_u64_max confirms u64::MAX takes the
seconds branch without panicking. No production code changed.

Validation: `cargo test -p ocean-surface-ui observatory::inspector::` — 5 passed,
0 failed (run with `-j 4` for this shared host's fd limit); `cargo fmt -p
ocean-surface-ui -- --check` clean.
