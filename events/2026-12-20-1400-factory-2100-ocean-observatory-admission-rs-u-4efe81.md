# Test validate_admission end to end

- worktree: factory/2100-ocean-observatory-admission-rs-u-4efe81
- date: 2026-12-20
- time: 14:00 EST
- agent: ocean-claude
- type: test
- area: ocean-observatory admission (#2100)
- validation: `cargo test -p ocean-observatory --lib admission` (22 passed) and `cargo test -p ocean-observatory --test admission_wiring_gate`.

Added in-file tests calling validate_admission directly: fresh admission, idempotent replay with fresh token, IdempotencyConflict (producer and parent), and UnsafeMetadata leaving both registries unchanged.
