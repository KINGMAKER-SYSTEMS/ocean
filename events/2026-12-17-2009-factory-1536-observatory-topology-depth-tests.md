# Observatory: unit-test admission `topology_depth`

- worktree: factory/1536-ocean-observatory-admission-rs-u-d80217 (off main c6c21608)
- date/time: 2026-12-17 20:09 UTC
- agent: glm-rt (Claude Code sonnet, factory run ocean-1536-d80217)
- type: test
- area: platform/ocean-os/crates/ocean-observatory/src/admission.rs

- Issue #1536: private `fn topology_depth` had parent-chain depth counting and its `CycleDetected`
  guard covered only indirectly. Added six tests to the existing `#[cfg(test)]` module, reusing its
  `node`/`snapshot` helpers: root node → 1; three-level chain (root ← child ← grandchild) → 3;
  unknown id → 1; parent missing from snapshot → 2; two-node cycle a→b→a and self-parent →
  `Err(AdmissionError::CycleDetected)`. Ok cases use `.unwrap()` because `AdmissionError` is not
  `PartialEq`; test-only, no production code touched.
- Validation (rt-server-1, Linux, cargo): `cargo test -p ocean-observatory topology_depth`
  → 6 passed, 0 failed; `cargo test -p ocean-observatory admission::` → 10 passed, 0 failed;
  `cargo fmt -p ocean-observatory -- --check` clean; `cargo clippy -p ocean-observatory --tests` clean.
