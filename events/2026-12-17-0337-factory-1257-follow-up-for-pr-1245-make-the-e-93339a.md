# Make the room_resources Unix socket fixture tolerate long scratch paths (#1257)

- worktree: factory/1257-follow-up-for-pr-1245-make-the-e-93339a
- date: 2026-12-17
- time: 03:37 UTC
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: ocean-agent/src/room_resources.rs

macOS caps AF_UNIX addresses at 104 bytes including the NUL terminator, and
the `in_root_aliases_remain_readable_and_special_files_are_refused` fixture
binds `<root>/socket` inside a `tempfile::TempDir`. Deep TMPDIR values (CI
sandboxes, nested worktrees) push that path past the cap, so the bind fails
with "path must be shorter than SUN_LEN" and the test panics. The tests
module now creates its scratch directory through `fixture_tempdir()`, which
falls back to `/tmp` or `/var/tmp` when the default TMPDIR path exceeds 64
bytes, leaving room for canonicalization growth plus `/root/socket` within
the 103-byte limit; non-Unix builds keep the plain TempDir. A new test,
`fixture_scratch_root_leaves_room_for_socket_addresses`, asserts the chosen
scratch root keeps `<root>/socket` within the sun_path budget.

Validation: `cargo test -p ocean-agent room_resources --locked` passes 24/24
under a deep TMPDIR; reverting the fixture to plain `TempDir::new()` makes
`in_root_aliases_remain_readable_and_special_files_are_refused` fail with
"path must be shorter than SUN_LEN", confirming the failure mode; rustfmt
check clean (`cargo fmt -p ocean-agent`).
