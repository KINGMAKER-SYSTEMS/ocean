# Unit-test is_image_path extension allowlist (#1398)

- worktree: factory/1398-ocean-tui-shell-kitty-rs-unit-te-eb9625
- date: 2026-12-17
- time: 11:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui shell::kitty` (see run result)

Added `is_image_path_allowlist_and_case_folding` to `shell/kitty.rs` tests: all 13
listed extensions (lower and upper case), `PHOTO.JPG`, `a.WebP` are true;
`notes.txt`, `archive.png.zip`, `Makefile`, `.png`, `dir/` are false. No production lines changed.
