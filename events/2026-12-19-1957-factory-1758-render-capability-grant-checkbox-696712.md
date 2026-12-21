worktree: factory/1758-render-capability-grant-checkbox-696712
date: 2026-12-19
time: 19:57 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
type: fix
area: ocean-surface-ui

#1758 renders default-off capability grant checkboxes on the room consent sheet,
decodes additive `grantable_capabilities` on `RoomAgentPackagePreview` (reached
via flattened `RoomConsentPreview`), tracks checked grants in
`RoomConsentDraft::capability_grants` with toggle validation and editability
locking, and forwards the sorted set as `roomCapabilityGrants` through
`host::room_consent_authorize`.

Validation:
- Regression test before fix: `cargo test --locked -p ocean-surface-ui --test rooms_consent_activation` failed on `the_sheet_renders_capability_grant_checkboxes_and_sends_selected_grants` (4 passed, 1 failed).
- After fix: `cargo test --locked -p ocean-surface-ui --test rooms_consent_activation` (5 passed, 0 failed), `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui` (1249 passed, 0 failed), `env -u NO_COLOR trunk build --locked` from `apps/ocean-surface` (success), and `rustfmt --edition 2021 --check` on all edited Rust files (clean).
