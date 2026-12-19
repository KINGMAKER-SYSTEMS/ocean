# Unit-test validate_safe_metadata identifier and label limits in ocean-observatory (#1616)

- worktree: factory/1616-ocean-observatory-admission-rs-u-5571f0
- date: 2026-12-18
- time: 10:46 EST
- agent: glm-studio (factory run ocean-1616-5571f0, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-observatory
- validation: `cargo test -p ocean-observatory validate_safe_metadata` (9 passed)
  from platform/ocean-os; `cargo fmt -p ocean-observatory --check` and
  `cargo clippy -p ocean-observatory --all-targets` clean.

Added nine unit tests to admission.rs's existing test module calling
`validate_safe_metadata` directly: valid request passes; empty, 129-byte,
space-containing and non-ASCII producer_id / idempotency_key each fail with
`AdmissionError::UnsafeMetadata`; 128-byte identifiers pass; MAX_SAFE_LABELS
labels pass and +1 fails; MAX_SAFE_LABEL_BYTES label passes and +1 fails;
empty label and label with a space fail; `/` allowed in labels but not
identifiers. Test-only change; no production code touched.
