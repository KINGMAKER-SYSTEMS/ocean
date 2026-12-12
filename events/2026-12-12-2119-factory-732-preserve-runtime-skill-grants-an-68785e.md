# Revalidate runtime skill grants against current main (#732)

- date: 2026-12-12
- time: 21:19 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/732-preserve-runtime-skill-grants-an-68785e
- type: safety repair reconciliation
- area: ocean-agent project snapshots; ocean-daemon read-only skill adapters

Retained the supplied repair commits and immutable events. Applied the three
newer public main commits locally without switching branches or merging, so the
candidate preserves #841's string query diagnostics and `project_open_code` wire
identity rather than reverting newer main behavior. Updated the owning directory-
only adapter contract and workspace index; no workflow/schema/deployment changes.

Validation: replayed `cargo test --locked -p ocean-daemon --bin ocean-daemon
project_compat_skill_ -- --test-threads=1` with only the two production repairs
disabled: 9 passed, 3 failed (runtime/process-directory authority, combined-source
overflow, unreadable source). Restored repairs: all 12 passed, including actual
HTTP adapters, live grant revocation, every granted source, and native survival.
Focused final checks/builds follow this entry. This is not independent approval;
final-head independent review and all existing approval holds remain required.
