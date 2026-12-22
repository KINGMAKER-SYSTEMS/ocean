# File preview refuses Ocean's config folder, including hard links

- worktree: factory/2511-file-preview-refuse-ocean-s-conf-b083e4
- date: 2026-12-22
- time: 09:42 UTC
- agent: claude (claude sonnet)
- type: fix
- area: ocean-os ocean-daemon src/filesystem.rs (#2511)
- validation: `cargo test -p ocean-daemon filesystem`; `cargo test -p ocean-daemon --bin ocean-daemon -- fs_file fs_dirs`; `cargo clippy -p ocean-daemon --tests`

`GET /v1/fs/file` now answers the private-file 403 for anything in the daemon's config folder (`OCEAN_CONFIG_DIR`, `XDG_CONFIG_HOME/ocean-rs` or `~/.config/ocean-rs`), whether or not the path exists, and for a hard link to a file in it. `GET /v1/fs/dirs?files=1` omits config files and hard links or symlinks to them. Response shapes are unchanged.
