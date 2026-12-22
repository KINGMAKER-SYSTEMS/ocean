# Unit-test FakeToolProvider::surface() scripted rounds

- worktree: factory/2273-ocean-runtime-fake-tool-provider-dd2900
- date: 2026-12-21
- time: 15:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-runtime tests (#2273)
- validation: `cargo test -p ocean-runtime --test fake_tool_provider_surface`; `cargo fmt -p ocean-runtime --check`.

Adds tests/fake_tool_provider_surface.rs covering the round-1 `surface_patch` tool call and the round-2+ clean completion. No src changes.
