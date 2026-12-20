# ocean-plugin plugin.rs unit tests for PluginTool::new and its inputSchema serde (#1788)

- worktree: factory/1788-ocean-plugin-plugin-rs-unit-test-58f90f
- date: 2026-12-19
- time: 07:08 UTC
- agent: glm-rt (claude sonnet) on rt-server-1 (factory run ocean-1788-58f90f, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-plugin
- validation: `cargo test --locked -p ocean-plugin --lib plugin::tests` (from `platform/ocean-os`) passed: 4 passed, 0 failed, 24 filtered out; `cargo fmt -- --check crates/ocean-plugin/src/plugin.rs` passed; `cargo clippy --locked -p ocean-plugin --lib --tests` exited 0 with no warnings.

Test-only change: added a `#[cfg(test)] mod tests` to `platform/ocean-os/crates/ocean-plugin/src/plugin.rs` pinning `PluginTool::new` (name, `description: None`, schema) and the wire shape: serialization emits the camel-case `inputSchema` key (never `input_schema`, and a `None` description serializes as null); an absent `inputSchema` deserializes to `Value::Null` (serde's `Default` for `Value` — the documented `{}` empty-object schema is applied at the manifest seam by `ToolDecl::into_plugin_tool`); and serialize/deserialize round trips preserve equality, both for a fully-populated tool and one built with `new`. No production code changed. Appended the PluginTool wire-shape bullet to the `crates/AGENTS.md` devlog.
