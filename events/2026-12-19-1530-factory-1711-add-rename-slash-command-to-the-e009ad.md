# Register /rename in native slash names and accept title-only session config PATCH (#1711)

- worktree: factory/1711-add-rename-slash-command-to-the-e009ad
- date: 2026-12-19
- time: 15:30 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: platform/ocean-os/crates/ocean-agent-sdk, platform/ocean-os/crates/ocean-daemon, platform/ocean-os/crates/ocean-tui

Added `"/rename"` to `ocean_agent_sdk::NATIVE_SLASH_NAMES` so it matches
`ocean-tui`'s `slash::COMMANDS` registry and reserves `/rename` against
project-compat commands. Made `model` optional in `PATCH /v1/agent/sessions/{id}/config`
so title-only `{"title": ...}` requests from `/rename` persist the user title
without requiring a model field (while rejecting empty `{}` bodies). Also updated
`SessionRailComponent` alongside `resume_sessions` on `SessionTitleResolved` and
added unit tests for the request body and local session-list update.

Validation:
- `cargo test --locked -p ocean-tui --bin ocean-tui -- project_compat_command_native_precedence_and_catalog_clear slash_rename_requires_title_and_preserves_spaces set_session_title_patches_config_with_title_body session_title_resolved_updates_resume_sessions_immediately` passed (4/4).
- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- session_config_http_patch_persists_user_title_and_source session_config_http_rejects_extra_keys_and_unknown_models_without_mutation project_compat_command_native_duplicates_malformed_and_bounds` passed (3/3).
- `rustfmt --edition 2021 --check` on all touched Rust files and `git diff --check` passed.
