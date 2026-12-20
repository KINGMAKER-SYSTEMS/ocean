# Verify extension enum wire names (#1820)

worktree: factory/1820-ocean-extension-unit-test-restar-71b96e
date: 2026-12-19
time: 13:20 UTC
agent: codex-rt (codex)
type: test
area: platform/ocean-os/crates/ocean-extension

Checked the literal name, Display output, serde round trip and one invalid name for each of RestartPolicy, ServiceHealthKind and ExternalKind. Added serde_json as a dev-dependency.

Validation: `cargo test -p ocean-extension --test enum_wire_names` passed all three tests. Targeted rustfmt and Clippy checks passed.
