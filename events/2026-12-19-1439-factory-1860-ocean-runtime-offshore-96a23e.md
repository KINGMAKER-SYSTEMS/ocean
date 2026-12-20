# Offshore pretty_json unit tests (#1860)

- worktree: factory/1860-ocean-runtime-unit-test-offshore-96a23e
- date: 2026-12-19
- time: 14:39 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-runtime

Added direct coverage for `tools::offshore::pretty_json` in the crate's test module: pretty-printing of compact objects (exact `serde_json::to_string_pretty` round trip plus newline), arrays and bare scalars, and byte-for-byte passthrough of non-JSON text, the empty string, and truncated JSON.

Validation: `cargo test -p ocean-runtime --lib tools::offshore::` passed (32 tests, including 3 new). `cargo fmt -p ocean-runtime -- --check` clean.
