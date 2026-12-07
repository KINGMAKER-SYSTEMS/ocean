# Registered text artifact byte-range characterization

date: 2026-12-07
time: 01:55 EST
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/624-correct-registered-artifact-byte-7b6660
type: test
area: platform/ocean-os/crates/ocean-runtime
issue: KINGMAKER-SYSTEMS/ocean#624

## Changes

- Removed the lossy RawProvider and misleading binary producer test; the real
  EchoProvider/durable_registry path now spills valid UTF-8 text containing NUL,
  a Euro sign, CRLF and a trailing newline, beyond spill and read limits.
- Characterized registered reads before and after all handles drop and registry
  recreation: exact continuation reconstruction, adjacent base64 ranges split
  inside the actual Euro sign, oversized byte-limit clamping, encoded responses
  below 32 KiB and no nested spill.
- Strengthened the continuation helper and corrected the module description;
  preserved line-read, profile-gate and session-isolation coverage. Updated the
  owning runtime devlog; no package or child-index routing changed.
- No runtime behavior, byte-insertion API, dependencies or network consumer changed.

## Validation

From `platform/ocean-os`, using the pinned Rust 1.97.0 toolchain via rustup proxies
and the factory scratch TMPDIR/CARGO_HOME/CARGO_TARGET_DIR, with RUSTC_WRAPPER
cleared to avoid the inherited sccache Unix socket path-length failure:

- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring` — PASS,
  10 tests, including the replacement text characterization.
- `cargo test --locked -p ocean-runtime --lib tools::read::tests` — BLOCKED
  before tests execute by existing E0308 at `src/tools/edit.rs:219`:
  `forward_mutations(Some(&sink), ...)` supplies `&Arc<Recording>` where
  `&Arc<dyn MutationSink>` is required. Confirmed the line exists at base HEAD;
  left unrelated source unchanged.
- `rustfmt --edition 2021 --check crates/ocean-runtime/tests/artifact_spill_wiring.rs`
  — PASS.
- `cargo clippy --locked -p ocean-runtime --test artifact_spill_wiring --no-deps`
  — PASS with existing needless-borrow warnings in `src/tools/grep.rs:127,136`.
  The same command with `-- -D warnings` fails on those unchanged base-HEAD lines.
- `git diff --check` — PASS.
