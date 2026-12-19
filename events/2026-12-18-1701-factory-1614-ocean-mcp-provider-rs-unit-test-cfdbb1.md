# Unit-test normalize_schema in ocean-mcp provider.rs (#1614)

- worktree: factory/1614-ocean-mcp-provider-rs-unit-test-cfdbb1
- date: 2026-12-18
- time: 17:01 UTC
- agent: glm-rt (claude sonnet) on maj (factory run ocean-1614-cfdbb1, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-mcp
- validation: `cargo test -p ocean-mcp --lib normalize_schema` (3 passed, 0 failed) from
  platform/ocean-os; `cargo fmt -p ocean-mcp -- --check` and `cargo clippy -p ocean-mcp --lib` clean.

Added three direct unit tests (test-only, no production code edits) to the existing
`#[cfg(test)]` module in `src/provider.rs`, pinning `normalize_schema`: an object
schema with properties/required/additionalProperties is returned unchanged both
structurally and byte-for-byte when serialized; an empty object stays `{}`; and
Value::Null, an array, a string, integers, floats, and bools each degrade to the
permissive `{"type":"object"}`.
