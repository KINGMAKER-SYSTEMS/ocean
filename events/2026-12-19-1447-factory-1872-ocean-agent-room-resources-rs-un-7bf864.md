# room_resources.rs confine refusal unit tests (#1872)

worktree: factory/1872-ocean-agent-room-resources-rs-un-7bf864
date: 2026-12-19
time: 14:47 UTC
agent: glm-studio (claude sonnet)
type: test
area: Ocean OS / ocean-agent

Added direct test-only coverage for the public path-confinement guard
`confine(canonical_root, relative)` in
`crates/ocean-agent/src/room_resources.rs`, issue #1872. A
`confine_fixture` helper builds a canonicalized scratch room root
(tempdir path canonicalized first) holding a real `sub/x.txt`.
`confine_refuses_absolute_paths` pins `Err(NotRelative)` for an absolute
path; `confine_refuses_dot_and_dot_dot_components` pins `Err(NotRelative)`
for `a/../b` and `./a`; `confine_refuses_missing_paths` pins
`Err(NotFound)` for a missing file; unix-only
`confine_refuses_symlink_escape` pins `Err(Escapes)` for a symlink inside
the root pointing at a file outside it; `confine_accepts_real_file_under_root`
pins `Ok` equal to the file's canonical path and starting with the root.
No production code changed.

Validation: rustfmt clean on ocean-agent (`cargo fmt -p ocean-agent
-- --check`); `cargo test --locked -p ocean-agent confine` — 6 passed,
0 failed (5 new plus the pre-existing confined-listing match); package
`cargo clippy --locked -p ocean-agent --tests` reports no diagnostics in
`room_resources.rs` (5 remaining warnings are pre-existing in
room_mail.rs, lib.rs and project_command.rs).
