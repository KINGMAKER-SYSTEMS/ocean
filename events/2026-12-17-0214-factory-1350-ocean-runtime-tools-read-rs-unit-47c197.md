# ocean-runtime read.rs pins clip_line markers with direct unit tests (#1350)

- worktree: factory/1350-ocean-runtime-tools-read-rs-unit-47c197
- date: 2026-12-17
- time: 0214 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1350-47c197, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-runtime/src/tools/read.rs

`clip_line` decides the "[line clipped]" markers agents see, but no test called it
directly. Added five unit tests to the read.rs tests module pinning: a short line with
overflow=false returns unchanged and unclipped; a short line with overflow=true ends
with "… [line clipped] [bytes 0..N]" where N is the input byte length; a longer line is
cut at exactly MAX_LINE_CHARS chars and ends with "[chars 1..MAX_LINE_CHARS+1]";
multibyte chars count as chars, not bytes (the cut lands on a char boundary); invalid
UTF-8 decodes lossily without panic. Test-only change; no non-test line changed.

Validation: `cd platform/ocean-os && cargo test -p ocean-runtime clip_line` — 5 passed,
0 failed.
