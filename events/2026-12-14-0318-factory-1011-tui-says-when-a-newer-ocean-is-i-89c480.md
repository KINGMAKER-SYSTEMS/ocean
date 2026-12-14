time: 2026-12-14 03:18 UTC
agent: codex-rt (codex)
worktree: factory/1011-tui-says-when-a-newer-ocean-is-i-89c480
type: feature
area: Ocean OS TUI

Check the installed Ocean build at startup and hourly using the existing daemon
health poll. Keep the restart notice in a quiet status row and preserve composer
input. Use the npm package version for tagged installs and the revision and
installation time for native artifacts. Use the daemon release label only when
its revision matches the installed native artifact.

Validation: `cargo test -p ocean-tui` passed with 605 tests and 4 ignored
using offline Cargo and a Git discovery ceiling at the factory scratch directory.
`cargo fmt -p ocean-tui -- --check` passed. Clippy passed for all ocean-tui
targets with `--allow clippy::unused_io_amount` for the existing
`daemon_boot.rs` test lint. The build-script fixture confirmed that the tag
`v0.2.4` embeds release `0.2.4` and the same branch name sets no release.
