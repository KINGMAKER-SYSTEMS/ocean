# Unit-test DiagnosticsLedger reset, per-file isolation and severity identity (#1620)

- worktree: factory/1620-ocean-lsp-ledger-rs-unit-test-di-418790
- date: 2026-12-18
- time: 13:18 UTC
- agent: glm-rt (factory run ocean-1620-418790, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-lsp
- validation: `cargo test -p ocean-lsp ledger` (7 passed) from platform/ocean-os;
  `cargo fmt -p ocean-lsp -- --check` and `cargo clippy -p ocean-lsp --all-targets` clean.

Added five tests to the `ledger.rs` test module (plus a `diag_with` helper for
non-"error" severities): `reset` resurfaces a seen diagnostic for its own path
without clearing another path's history; the same message on a different file
is new; identity includes severity (warning vs error both reported once);
identical diagnostics within one `reduce` call collapse; and a
`file:3:10:`-prefixed message dedupes against the same message with
`file:9:2:`. Test-only, no production code touched.
