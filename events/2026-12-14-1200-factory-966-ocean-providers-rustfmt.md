time: 2026-12-14 12:00 UTC
agent: ocean-api
worktree: factory/966-ocean-providers-src-lib-rs-is-no-4daa78
type: chore
area: Ocean OS provider crate formatting

Ran rustfmt on platform/ocean-os/crates/ocean-providers/src/lib.rs only
(formatting-only, no logic edits) so `cargo fmt --all -- --check` passes.
Validation: `cargo fmt --all -- --check` exit 0; `cargo test -p ocean-providers
--lib` 142 passed, 0 failed.
