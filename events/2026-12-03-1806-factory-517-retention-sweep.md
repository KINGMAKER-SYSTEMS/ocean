# Abandoned-session artifact retention sweep

- date: 2026-12-03
- time: 18:06 UTC
- worktree: factory/517-persist-exact-session-tool-artif-081673
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: review repair
- area: ocean-runtime durable artifacts; issue #517 / PR #560

## Change

Confirmed the finding: session recovery alone never collects abandoned sessions.
Artifact-enabled bound acquisitions now opportunistically sweep other sessions,
once on first acquisition and at most hourly thereafter. The sweep inspects
metadata only, removes expired finalized files and old expiration markers, and
removes empty session directories non-recursively. It skips symlinks and unknown
files; a per-session failure does not stop the remaining sessions. The opening
session keeps its existing recovery/expiration-marker behavior. Collected URIs
report missing without leaking existence across sessions. No dependency, CI,
permission, profile, or active-run pin semantics changed.

## Validation

Commands run from `platform/ocean-os/`:

- `cargo test --locked -p ocean-runtime --lib artifacts::tests` — 16 passed.
- `cargo test --locked -p ocean-runtime --lib artifact_acquisition_collects_abandoned_sessions_and_throttles_sweeps` — 1 passed.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring` — 9 passed.
- `cargo test --locked -p ocean-agent production_registry_artifacts_survive_restart` — 1 passed.
- `rustfmt --edition 2021 --check crates/ocean-runtime/src/artifacts.rs crates/ocean-runtime/src/capability.rs` — passed.
- `git diff --check` — passed.

Additional checks exposed unrelated existing failures, left unchanged:

- `cargo test --locked -p ocean-runtime --lib capability::tests` — 14 passed;
  `builtin_provider_returns_all_default_tools` and
  `registry_builtin_only_matches_default_tools` expect a tool list without
  the existing `ast_grep` injection.
- `cargo fmt --all -- --check` — existing formatting differences in daemon,
  hashline, oauth and TUI files. Unrelated automatic formatting was reverted.
- `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings` —
  existing `doc_lazy_continuation` errors in ocean-hashline/src/snapshot.rs.
- `cargo clippy --locked -p ocean-runtime --all-targets --no-deps -- -D warnings`
  — existing needless generic argument borrows in tools/grep.rs.
- `cargo clippy --locked -p ocean-runtime --all-targets --no-deps -- -D warnings -A clippy::needless_borrows_for_generic_args`
  — existing needless borrows in tests/cwd_binding.rs.

Factory owns commits and publication; changes and this receipt remain local.
