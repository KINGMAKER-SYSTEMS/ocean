date: 2026-12-19
time: 15:52 EST
worktree: factory/2017-add-raii-temporary-chrome-profil-34101a
agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
type: feature
area: ocean-browser

Added TempProfileDir (RAII, removed on drop) and prepare_isolated_profile in the legacy-chromium launch module: unique owner-only session directories, seed validation before any destination is created (existing directory, everyday and configured Chrome roots including channels and aliases, temp root nested in seed), and a recursive copy that skips Singleton*/DevToolsActivePort/LOCK/RunningChromeVersion, symlinks and special files. No launch or BrowserHandle changes (#2017).

validation: `cargo test -p ocean-browser --features legacy-chromium --lib launch::` (11 passed); `cargo clippy -p ocean-browser --features legacy-chromium -- -D warnings` clean; `cargo test -p ocean-browser` ok; rustfmt --check on launch.rs.
