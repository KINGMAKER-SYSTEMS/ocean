time: [23:30 EST] [12-01-26] (2026-12-02 04:30 UTC)
agent: [Codex] [GPT-6] [PR342 recovery builder]
worktree: [codex/pr342-recovery]
type: [refactor] [handoff]: Recover PR #342 / issue #274
area: [backend] [testing]

Reconciled original PR head `907539003d91d970cbaf9a0f2f6e47b4222524b7`
with pinned canonical main `6832d2ef44b1333ae10398e8dfaa662b4cf7bdd1`.
The only merge conflict was the runtime devlog completion receipts. Retained
main's hashline record and the artifact namespace contract; moved this PR's
historical receipt below. Main's shared scratch receipt, hashline implementation
and hashline tests remain byte-identical. Existing events and legacy events.md
are unchanged.

The original implementation retains UUIDv4 per-store artifact namespaces and
creation sequences, so stale or legacy links cannot alias output in a fresh
store. Spill and command minimization assertions use returned opaque IDs.
Recovery additionally formats three modified test assertions without changing
their behavior. No production behavior beyond the original artifact repair was
introduced.

Validation on the Mac mini, Rust 1.97.0, own worktree target, CARGO_BUILD_JOBS=2:
- `cargo test --locked -p ocean-runtime --lib artifacts::tests`: 12 passed.
- `cargo test --locked -p ocean-runtime --lib output_economy::tests`: 10 passed.
- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring --test m2a_characterization --test m2b_command_minimization --test hashline_wiring`: 4 + 11 + 1 + 5 passed.
- `rustfmt --edition 2021 --check` on the five changed Rust files: passed.
- `git diff --check`: passed.

These are targeted fixture checks, not a daemon restart, live acceptance,
deployment, or comprehensive review of the upstream hashline implementation.
Independent exact-head review, explicit approvals and required builds remain
release gates; this builder does not push, mark ready, merge, or deploy.

Devlog pass: retained the runtime artifact namespace contract. Parent guides and
child indexes stay unchanged because ownership, structure and workflow are
unchanged. The latest explicit user instruction governs this new immutable root
event over stale instructions requesting legacy ledger appends.

Historical PR274 receipt moved from the runtime guide (previous owner's claim,
not newly repeated full-suite verification):

- Issue #274: added per-store UUID artifact namespaces and stale-link restart regressions; existing spill/minimization tests now use opaque returned IDs. Agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol). Validation: `cargo test -p ocean-runtime` (passed). Canonical ledger append deferred under the factory working-copy-only restriction; this receipt is retained for worktree `factory/274-spilled-artifact-ids-restart-at-cfb352`, 2026-12-01 22:47.
