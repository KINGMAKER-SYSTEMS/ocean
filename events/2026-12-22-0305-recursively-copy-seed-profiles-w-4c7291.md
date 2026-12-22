# Recursively copy seed profiles with runtime-artifact and special-file skipping

- worktree: factory/2041-recursively-copy-seed-profiles-w-4c7291
- date: 2026-12-22
- time: 03:05 UTC
- agent: ocean-glm (Ocean glm/glm-5.4, glm-5.3-flash)
- type: feature
- area: ocean-os ocean-browser launch seed-copy (#2041)
- validation: `cargo test --locked -p ocean-browser --features legacy-chromium` (35 passed, 4 new copy tests); `cargo test --locked -p ocean-browser`; `cargo clippy --locked -p ocean-browser --features legacy-chromium -- -D warnings`; `cargo check --locked --workspace`; `rustfmt --edition 2021` on launch.rs.

`prepare_isolated_profile` now copies the validated seed into the fresh
session directory via the new `copy_profile_tree`. The Unix traversal
(`copy_dir_fd`, `open_entry`, `list_dir_names`, `skip_vanished_open`) walks
`openat`/`fstatat`/`fdopendir` handles with `O_NOFOLLOW`, so only regular
files and directories are copied and the seed is never written to; the
non-Unix fallback mirrors the contract with `read_dir` file types.
`SingletonLock`, `SingletonSocket`, `SingletonCookie`, `DevToolsActivePort`,
`LOCK`, `RunningChromeVersion`, sockets, FIFOs and symlinks (including broken
links) are skipped; a copy that fails partway drops the `TempProfileDir`
guard so the partial destination is removed. `libc` moved behind the
`legacy-chromium` feature dependency, keeping the default build stub-shaped.
