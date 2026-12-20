worktree: factory/1758-render-capability-grant-checkbox-696712
date: 2026-12-19
time: 20:34 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
type: fix
area: ocean-surface-ui

Addressed second-round Codex pre-push review findings on #1758:
- Routed unowned unbound Local agents (absent from `agent_owners`) through the native bootstrap path (`Rooms::add_agent` -> `room_agent_bootstrap`) before opening consent in `rooms_workspace/agents.rs`.
- Added `consent_authorize_step` in `rooms.rs` to classify `room_owner_required` when `github_read` was submitted as a retryable fresh-review refusal ("Only a room owner can grant github_read."), and restricted grant-specific `invalid_request` ("That grant selection could not be confirmed.") strictly to authorization (preserving generic preview/revoke refusal text elsewhere).
- Kept grant-refusal reasons strictly on `RoomConsentDraft.consumed_reason` without publishing them to the shared composer `status`, and cleared matching `INVALID_GRANTS_STATUS` on grant toggle, draft retirement, or successful/declined authorization.
- Fixed `.rooms-workspace__consent` grid sizing (`grid-template-columns: minmax(0, 1fr)`, `grid-auto-rows: max-content`) and added `min-width: 0` / `overflow-wrap: anywhere` to digest, capability chips/summaries, error text, and grant option rows in `styles/rooms-workspace.css` so the digest never collapses to 0px and long grant names wrap within the sheet width.

Validation:
- `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui`: 1250 passed, 0 failed.
- `cargo test --locked -p ocean-surface-ui --test rooms_consent_activation --test room_details_drawer --test dead_selector_removal`: 17 passed, 0 failed (5 + 8 + 4).
- `env -u NO_COLOR trunk build --locked` from `apps/ocean-surface`: success.
- `cargo fmt --manifest-path apps/ocean-surface/crates/ocean-surface-ui/Cargo.toml -- --check`: clean.
