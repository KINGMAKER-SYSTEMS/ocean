# Fix flaky cross-process acquisition readiness marker

- worktree: factory/2183-fix-red-checks-on-main-build-bui-dffb31
- date: 2026-12-21
- time: 09:30 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: ocean-daemon extension registry transaction tests (#2183)
- validation: `cargo test -p ocean-daemon --bin ocean-daemon a3a_cross_process` and `rustfmt --check`.

`a3a_cross_process_live_acquisition_blocks_both_orphan_sweeps` failed on main with `ParseSimpleLength { len: 0 }`: the parent read the child's readiness file after `fs::write` had created it but before the contents landed. The child now writes a staged file and renames it into place, and the parent retries until the marker parses as a UUID.
