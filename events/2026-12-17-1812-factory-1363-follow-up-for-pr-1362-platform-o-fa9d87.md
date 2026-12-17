# Follow-up for PR #1362: Shorten extension_registry fixture scratch roots for long-path Unix socket binds (#1363)

- worktree: factory/1363-follow-up-for-pr-1362-platform-o-fa9d87
- date: 2026-12-17
- time: 18:12 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash)
- type: test
- area: platform/ocean-os/crates/ocean-daemon/src/extension_registry.rs
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon -- --exact
  extension_registry::tests::fixture_scratch_root_leaves_room_for_socket_addresses
  extension_registry::tests::publication_marker_unsafe_types_are_refused_without_following_or_blocking
  extension_registry::tests::registry_entry_precheck_refuses_symlink_fifo_and_socket`
  (3 passed, 0 failed); `cargo fmt --check -p ocean-daemon` clean;
  `cargo clippy --locked -p ocean-daemon --bin ocean-daemon` exits 0 with only
  pre-existing warnings.

Mirrored the PR #1245/#1362 long-scratch-path fix into the
`extension_registry.rs` test module: the two `#[cfg(unix)]` fixtures that bind
Unix sockets (`publication_marker_unsafe_types_are_refused_without_following_or_blocking`
at the former `fixture()` and `registry_entry_precheck_refuses_symlink_fifo_and_socket`)
now allocate their `tempfile::TempDir` through a new `fixture_tempdir()` helper
that falls back to `/tmp` or `/var/tmp` when the default scratch path exceeds
64 bytes, keeping `<root>/...` socket addresses within the 103-byte macOS
`sun_path` limit. Added
`fixture_scratch_root_leaves_room_for_socket_addresses`, which canonicalizes
the fixture root and asserts the longest bound path (`<root>/extensions/stage-a-publication.json`)
fits the budget. Non-Unix builds keep a plain `TempDir::new()` helper. No
production lines changed; all edits are inside `mod tests`.
