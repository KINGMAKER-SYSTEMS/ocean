# ocean-daemon extension_registry socket fixtures under long TMPDIR (#1286)

- worktree: factory/1286-follow-up-for-pr-1283-find-out-w-0adec3
- date: 2026-12-17
- time: 18:29 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-daemon/src/extension_registry.rs

Two `extension_registry::tests` bound Unix sockets under `tempfile::tempdir()`,
which follows TMPDIR. With a long TMPDIR the socket path exceeded SUN_LEN and
`UnixListener::bind` failed with "path must be shorter than SUN_LEN":
`publication_marker_unsafe_types_are_refused_without_following_or_blocking`
and `registry_entry_precheck_refuses_symlink_fifo_and_socket`. Added a test-only
`short_tempdir()` helper (/tmp on Unix) used by `fixture()` and that test. No
production code changed. CI runs on ubuntu-latest with /tmp and does not skip
these tests.

Validation: `cargo test -p ocean-daemon extension_registry:: --locked`; rustfmt check.
