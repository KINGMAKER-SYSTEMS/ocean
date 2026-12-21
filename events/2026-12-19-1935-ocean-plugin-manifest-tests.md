worktree: factory/1935-ocean-plugin-manifest-rs-unit-te-0ec99e
date: 2026-12-19
time: 13:51 America/New_York
agent: codex (codex)
type: test
area: ocean-plugin

#1935 adds direct unit coverage for `ToolDecl::into_plugin_tool`, including its
empty-object schema default, field preservation, schema passthrough, and both
supported TOML spellings for the input schema.

Validation: `cargo test --locked -p ocean-plugin manifest::` passed (5 tests).
