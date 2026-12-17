# Update the drawer test's stale "none" expectation (#1222)

- worktree: factory/1222-follow-up-for-pr-1192-update-the-281886
- date: 2026-12-17
- time: 03:30 UTC
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: ocean-surface-ui/tests/room_details_drawer.rs

The drawer guard `bind_and_unbind_are_the_only_patch_callers_and_send_string_or_explicit_null`
still pinned the unbound default-folder label as `"none"`, a single word that
survives the file's whitespace squash. The production label became
`"No workspace bound"` in #1100 (b02692b2), so the guard had been stale since.
Updated the needle to the squashed form `Noworkspacebound` — the same convention
`tests/directory_selection.rs` already uses for multi-word literals
(`"Otherabsolutepath\u{2026}"`) — and refreshed the adjacent Design §5.2 comment.

Validation: `cargo test --locked -p ocean-surface-ui --test room_details_drawer`
passes 8/8; `rustfmt --edition 2021 --check` clean on the changed file.
