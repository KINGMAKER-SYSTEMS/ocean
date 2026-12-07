---
date: 2026-12-07
time: "01:54 -05:00"
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
worktree: factory/625-add-lossless-byte-insertion-and-6bae9d
type: feature
area: ocean-runtime session artifacts
---

## Issue #625 — lossless artifact bodies

Artifact retains one byte vector with a borrowed optional UTF-8 view. Text puts
and pins share byte insertion. Durable framing, opaque IDs, ownership, caps,
retention and pin publication remain unchanged; binary bodies now recover into
the store and count toward session pressure. Resolvers preserve exact bytes.
The separate 75-line integration regression directly inserts binary via the
provider store and tests ephemeral/durable registry paging, split Euro bytes,
binary line refusal, foreign-session refusal and full-handle-drop recovery with
exact store accounting. The existing text-range characterization is unchanged.

A preexisting edit-test compile error blocked all library tests: added an explicit
Arc trait-object coercion at its forwarding call (test-only, no runtime change).
No web-fetch consumer, deployment, paid calls or workflow changes.

## Validation (from platform/ocean-os)

- `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`: 11 passed.
- `cargo test --locked -p ocean-runtime --lib artifacts::tests`: 17 passed.
- `cargo test --locked -p ocean-runtime --lib tools::artifact_resource::tests`: 4 passed.
- `cargo test --locked -p ocean-runtime --lib tools::read::tests`: 9 passed.
- `cargo test --locked -p ocean-runtime --lib capability::session_store_tests`: 6 passed.
- `cargo test --locked -p ocean-runtime --lib output_economy::tests`: 10 passed.
- `cargo test --locked -p ocean-runtime --test m2a_characterization --test m2b_command_minimization`: 11 + 1 passed.
- `cargo test --locked -p ocean-runtime --lib tools::edit::tests`: 2 passed.
- Changed Rust files: `rustfmt --edition 2021 --config skip_children=true --check`.
- `git diff --check`.

Existing unused-workspace-dependency and unused hashline test-gate warnings remain.

Independent read-only review found no source defects; corrected its documentation
finding by moving the runtime artifact note out of the non-default-members section.
