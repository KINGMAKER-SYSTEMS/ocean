---
date: 2026-12-04
time: "11:57 UTC"
agent: ocean-codex
worktree: factory/597-document-room-device-actions-and-7bfa75
type: documentation
area: ocean-os Room device actions
---

## Change

Issue #597: add the operator-facing `docs/DEVICE_ACTIONS.md` guide and inert
`docs/devices.toml.example` containing all eight requested action contracts.
Document current parser, authority, SSH identity/host verification, audit and
nonretry semantics; label device interfaces and deployments as pending.
Update documentation discovery and owning devlogs. Add a production-registry
loader regression for the checked-in example; no runtime authority or transport
changes, provisioning, credentials, packages, or live device calls.

## Validation

Commands run from `platform/ocean-os` with factory-local TMPDIR, CARGO_HOME and
CARGO_TARGET_DIR. RUSTC_WRAPPER was cleared after sccache rejected the long
factory TMPDIR socket path.

- `cargo check --locked -p ocean-daemon`: PASS (existing warnings).
- `cargo xtask docs-check`: PASS (32 packages, 175 Markdown files, 231 links).
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/device_actions/registry.rs`: PASS.
- `git diff --check`: PASS.
- `cargo fmt --all -- --check`: BLOCKED by existing formatting in
  `ocean-hashline/tests/integration.rs`, `ocean-oauth/src/providers.rs` and
  `ocean-tui/src/shell/slash.rs`. Unrelated formatter changes were reverted.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon checked_in_device_example_loads_through_production_registry`:
  BLOCKED by existing test compilation errors in `room_tools.rs`:1248
  (`RunTracker::start` expects Option<u64>) and :1392 (non-move closure).
- Offline isolated harness under `.factory-scratch/tmp/registry-check` includes
  the unmodified production `registry.rs` module with serde/toml/regex/tempfile
  dependencies: `cargo test --offline --manifest-path .factory-scratch/tmp/registry-check/Cargo.toml registry::tests::`
  (from repository root): PASS, all 12 registry tests, including the new example
  regression. This does not replace the blocked daemon target gate.

Exact-head independent approval and passing normal checks remain merge-owner
requirements; no merge or deployment is performed by this worker.
