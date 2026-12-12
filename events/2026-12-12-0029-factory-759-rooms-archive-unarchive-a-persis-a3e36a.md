# Reversible persistent room archives

- date: 2026-12-12
- time: 00:29 UTC
- agent: codex-rt (codex)
- worktree: factory/759-rooms-archive-unarchive-a-persis-a3e36a
- type: feature
- area: Ocean OS persistent rooms (#759)

Archive state lives in owner-local room preferences. The list projects it and
filters it before cursor pagination. Archive-only writes preserve mute, and
legacy mute writes preserve archive state.

The command `cargo test --offline --locked -p ocean-daemon --bin ocean-daemon persistent_rooms::tests::wire_fixtures` passed both tests.
The route regression found the archived room in the default list, compared its
full detail across the round trip, and posted a message while archived.
