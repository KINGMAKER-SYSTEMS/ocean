worktree: factory/1758-render-capability-grant-checkbox-696712
date: 2026-12-19
time: 20:15 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
type: fix
area: ocean-surface-ui

Addressed Codex pre-push review findings on #1758:
- Bounded `.rooms-workspace__consent` height (`flex: 0 1 auto`, `min-height: 0`, `max-height: calc(100% - 68px)`, `overflow-y: auto`) above `.rooms-workspace__right-list` so growing grant lists keep the authorization button reachable.
- Surfaced grant-specific daemon refusal reasons (`github_read_profile_pin_required`, `capability_not_grantable`, `capability_not_requested`, `invalid_capability`), switched consumed consent drafts to a fresh-preview `"Review again"` action (never replaying consumed decision ids), and exposed native `"Review"` in `AgentBindingMenu` for unbound Local agents on the roster.
- Enforced `MAX_CONSENT_GRANTS_DIALOG_CHARS` (1024, matching `ocean-tauri`'s `MAX_DIALOG_CAPS_CHARS`) in `RoomConsentDraft` and disabled overflowing unchecked boxes; preserved the editable draft on pre-dispatch `invalid_request` refusals.

Validation:
- `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui`: 1250 passed, 0 failed.
- `cargo test --locked -p ocean-surface-ui --test rooms_consent_activation --test room_details_drawer --test dead_selector_removal`: 17 passed, 0 failed (5 + 8 + 4).
- `env -u NO_COLOR trunk build --locked` from `apps/ocean-surface`: success.
- `cargo fmt --manifest-path apps/ocean-surface/crates/ocean-surface-ui/Cargo.toml -- --check`: clean.
