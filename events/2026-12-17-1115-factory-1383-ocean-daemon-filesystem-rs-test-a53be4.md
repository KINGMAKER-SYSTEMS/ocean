# Test the $HOME sandbox against ../ traversal and inside-home symlinks (#1383)

- worktree: factory/1383-ocean-daemon-filesystem-rs-test-a53be4
- date: 2026-12-17
- time: 11:15 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `TMPDIR=/tmp cargo test --locked -p ocean-daemon --bin ocean-daemon fs_` (13 passed, 0 failed; the sandbox tests need the default temp dir outside `$HOME`)

Added two `#[cfg(unix)]` handler tests next to the existing fs sandbox tests in `crates/ocean-daemon/src/main.rs`:
`fs_endpoints_refuse_dotdot_traversal_out_of_home` proves `fs_file` and `fs_dirs` return 403 for `~/..`
and for `~/../<sibling of $HOME>` — paths that lexically start with `$HOME` but canonicalize outside it,
so a check run before canonicalizing would let them through. `fs_endpoints_serve_symlinks_that_stay_inside_home`
proves a symlink under `$HOME` pointing at another file (or directory) inside `$HOME` is still served (200).
Symlink-escape coverage (link under `$HOME` pointing outside) already existed on main as
`fs_endpoints_reject_symlink_escape_outside_home`. No production lines changed.
