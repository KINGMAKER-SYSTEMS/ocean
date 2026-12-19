# Test SqliteRoomStore::remove_human_attachment guards

- worktree: factory/2052-ocean-store-unit-test-sqliteroom-dbb6ae
- date: 2026-12-20
- time: 12:00 EST
- agent: ocean-claude
- type: test
- area: ocean-store (#2052)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-store --test human_attachment_removal` passed (5 tests).

New tests/human_attachment_removal.rs calls remove_human_attachment directly: human success with marker, non-human refused, non-roster refused, unknown id, closed room.
