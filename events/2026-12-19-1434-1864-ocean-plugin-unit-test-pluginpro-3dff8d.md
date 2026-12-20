# Plugin provider tool names after connection (#1864)

- worktree: factory/1864-ocean-plugin-unit-test-pluginpro-3dff8d
- date: 2026-12-19
- time: 14:34 UTC
- agent: codex-rt (codex)
- type: test
- area: platform/ocean-os/crates/ocean-plugin/src/provider.rs

Reused FakePlugin to verify that tool_names() preserves namespace and listing order and yields no names when discovery fails with Unavailable health.

Validation: `cargo test -p ocean-plugin provider::` passed all nine tests. File-level rustfmt and git diff --check passed.
