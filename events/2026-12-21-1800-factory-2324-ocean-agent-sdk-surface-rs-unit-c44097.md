# Unit-test the surface string_id newtypes

- worktree: factory/2324-ocean-agent-sdk-surface-rs-unit-c44097
- date: 2026-12-21
- time: 18:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent-sdk tests/surface_string_ids.rs (#2324)
- validation: `cargo test --locked -p ocean-agent-sdk --test surface_string_ids`; `rustfmt --check` on the new file.

Test-only: SurfaceId, CanvasId, ComponentId, PatchId and EdgeId now have direct tests for new/as_str/into_inner, From<String>/From<&str>, Display, transparent serde and equality/hash/ordering. No src changes.
