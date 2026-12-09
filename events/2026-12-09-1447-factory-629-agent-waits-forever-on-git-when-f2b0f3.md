# Bound session Git metadata probes

- date: 2026-12-09
- time: 14:47 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/629-agent-waits-forever-on-git-when-f2b0f3
- type: fix
- area: platform/ocean-os/crates/ocean-agent session workspace binding

## Change

Route workspace-root, branch and short-commit rev-parse probes through a shared
synchronous two-second deadline. Kill and reap children on timeout or wait error.
Keep the existing cwd fallback, absent metadata, detached-HEAD handling and lossy
UTF-8 projection. No dependencies or session schema changes.

Add isolated regression tests for hung-process termination/reaping, unavailable
workspaces, trimmed/empty/failed/missing commands, normal nested-repository
resolution and detached HEAD. Update the owning crate contract with the deadline
and focused verification command; no child-index changes are needed.

## Validation

Commands run from `platform/ocean-os`, with TMPDIR, CARGO_HOME and
CARGO_TARGET_DIR pointing into this worktree's `.factory-scratch`:

- `cargo test --locked -p ocean-agent --lib session::git_probe_tests` — passed,
  4 tests, 0 failures.
- `cargo fmt -p ocean-agent -- --check` — passed.
- `git diff --check` — passed.
- `cargo clippy --locked -p ocean-agent --lib --tests -- -D warnings` — blocked by
  existing `doc_lazy_continuation` errors in ocean-hashline/src/snapshot.rs.
- `cargo clippy --locked -p ocean-agent --lib --tests --no-deps -- -D warnings` —
  blocked by existing unused functions and lints in unchanged ocean-agent code
  (project.rs, session load/detail, oauth_refresh.rs, room_mail.rs and lib.rs).
  No diagnostic points to the new probe helper or tests.
- Independent read-only review of the source diff found no actionable defects.

No daemon deployment, restart, external publication or full-suite run performed.
