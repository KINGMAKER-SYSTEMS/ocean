# Direct unit coverage for Gemini provider helpers (#1591)

- worktree: factory/1591-ocean-protocol-providers-google-54e523
- date: 2026-12-18
- time: 05:16 EST
- agent: ocean-ec (factory run ocean-1591-54e523, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: From `platform/ocean-os`, `cargo test -p ocean-protocol --lib providers::google` passed all 40 tests with the local compiler wrapper disabled. File-scoped `rustfmt --check` and `cargo clippy -p ocean-protocol --lib` passed.

Added direct tests for every thinking level on Gemini 2.5, 3, and prefixed 4 model IDs, and for recursive schema projection through `properties`, `items`, and `anyOf`. No production code changed.
