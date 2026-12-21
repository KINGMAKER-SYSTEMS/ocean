# Add TempProfileDir RAII guard and unique private session directories

- worktree: factory/2039-add-tempprofiledir-raii-guard-an-e03ae9
- date: 2026-12-20
- time: 15:00 EST
- agent: ocean-luna
- type: feature
- area: ocean-browser (#2039, part of #2017)
- validation: `cargo test -p ocean-browser --features legacy-chromium launch::tests`, `cargo clippy -p ocean-browser --features legacy-chromium -- -D warnings`, `cargo test -p ocean-browser`.

Behind the default-off legacy-chromium gate, launch.rs gains the TempProfileDir guard (path(), Drop removes the directory), a private create_session_dir helper (unique name, 0700 on Unix) and the prepare_isolated_profile signature. Seed validation and copying are a stub that returns the empty session dir; launch(), launch_fresh(), LaunchConfig, LaunchedChrome and BrowserHandle are unchanged.
