# artifact_resource registry_for tests (#1893)

- worktree: factory/1893-ocean-runtime-artifact-resource-e24aaf
- date: 2026-12-19
- time: 16:22 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-runtime

Added direct unit coverage for `registry_for` in
`crates/ocean-runtime/src/tools/artifact_resource.rs`: a stored
`artifact://` id resolves to its bytes through the returned registry, an
unknown `artifact://` id fails closed with `NotFound`, and a non-artifact
scheme (`session://`) stays unregistered.

Validation: `cargo test -p ocean-runtime artifact_resource` passed (7 tests);
`cargo fmt -p ocean-runtime -- --check` and `cargo clippy -p ocean-runtime
--lib --tests` clean for the changed file.
