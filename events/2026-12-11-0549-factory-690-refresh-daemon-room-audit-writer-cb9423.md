# Refresh the daemon room audit writer scan (#690)

- date: 2026-12-11
- time: 05:49 UTC
- worktree: factory/690-refresh-daemon-room-audit-writer-cb9423
- agent: codex-rt (codex)
- type: fix
- area: ocean-os daemon room audit coverage

Include room_mail_drafts.rs in the source scan, retaining the file-count guard
and every existing per-type assertion. The six store sources contain eleven
distinct room audit types, all covered by the existing renderer. Mail drafts
write version, decision and delivery records, not transcript audits; no
additional render rule is warranted.

## Validation

From `platform/ocean-os` on the local macOS worker:
- `cargo test --locked -p ocean-daemon persistent_rooms::tests::every_store_audit_writer_has_a_render_rule`: passed (1 test).
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --tests`: completed with existing warnings.

Hosted Ubuntu verification remains pending. The #682 CI skip-list owner can
remove exactly `persistent_rooms::tests::every_store_audit_writer_has_a_render_rule`
after hosted verification, in an authorized workflow change. No workflow,
dependencies or production render behavior changed.
