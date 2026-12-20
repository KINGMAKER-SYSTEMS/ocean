worktree: factory/1969-ocean-runtime-resource-uri-rs-un-920144
date: 2026-12-19
time: 20:17 UTC
agent: qwen4
type: test
area: ocean-runtime

#1969 adds a unit test in `resource_uri.rs` that calls
`ResourceRegistry::register` directly: an empty registry reports `has` false
and `get` None for unregistered kinds, registering one resolver makes the kind
present with a single `kinds()` entry, and registering a second resolver of
the same kind replaces the first — resolution and `get` then use the
replacement. Test-only; no production code changes.

Validation: `cargo test -p ocean-runtime resource_uri::` passed (21 lib tests,
including the new one).
