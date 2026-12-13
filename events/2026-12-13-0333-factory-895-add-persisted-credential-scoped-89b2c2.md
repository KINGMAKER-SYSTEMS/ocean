# Persist credential-scoped provider refusals

- date: 2026-12-13
- time: 03:33 UTC
- worktree: factory/895-add-persisted-credential-scoped-89b2c2
- agent: codex-rt (codex)
- type: feature
- area: platform/ocean-os (ocean-providers)

Issue #895 adds storage for provider-wide and model-specific refusal observations.
The store fingerprints credentials with SHA-256, caps expiry at six hours, and
uses the existing auth-file lock and atomic publisher.

Validation: `cargo test -p ocean-providers refusals` passed all eight tests.
`cargo clippy --locked -p ocean-providers --all-targets` completed with three
existing warnings in lib.rs. The new module passes rustfmt. Crate-wide
formatting flagged existing fallback code that issue #895 asks to preserve.
