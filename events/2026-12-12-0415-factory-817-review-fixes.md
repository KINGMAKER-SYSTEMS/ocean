# Room convening policy review fixes

- worktree: `factory/817-add-durable-owner-controlled-roo-febcb3`
- date: 2026-12-12
- time: 04:15
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: review-fix
- area: ocean-store, ocean-daemon room profiles

Addressed all four distinct findings (the supplied list duplicated each).
Fresh enabled/disable decisions require the credential-bound current room owner;
Member refusals preserve the profile, replay ledger and transcript. Stored opt-in
is bound to its approving decision; the actual legacy upsert invalidates it.
Schema inspection and both additive columns migrate under one IMMEDIATE lock.
Route replay uses a pinned base-serializer digest rather than a new approval.

Validation (Rust 1.97.0): store profile tests 16 passed; daemon profile tests 8
passed; changed-source rustfmt and store strict Clippy passed. Workspace fmt
reports pre-existing unrelated differences; daemon strict Clippy is blocked by
pre-existing ocean-hashline snapshot.rs doc-list indentation errors.
