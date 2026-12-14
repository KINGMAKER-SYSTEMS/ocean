time: 2026-12-14 02:07 UTC
agent: codex
worktree: factory/1008-health-and-ocean-version-report-8a3eb1
type: feature
area: Ocean OS daemon, TUI, and installers

Ocean daemon and TUI builds now embed a full revision from the explicit build
environment or local git, falling back to `unknown` without git. `/health`
reports the full revision and optional release while preserving its existing
version and short-revision fields, and `ocean --version` reports release/dev
identity with the short revision. The daemon updater and daemon/TUI installers
pass the exact source revision into Cargo.

Validation: `cargo fmt -p ocean-daemon -p ocean-tui -- --check` exit 0;
`bash -n ops/install-ocean-daemon.sh ops/update-ocean-daemon.sh
ops/install-ocean-tui.sh` exit 0; both build scripts emitted
`OCEAN_BUILD_REVISION=unknown` when run with the override unset and no git on
PATH.
`python3 -m unittest ops.test_install_ocean_daemon.InstallerFixture
ops.test_update_ocean_daemon.UpdaterFixture` passed 33 tests.
`cargo test --locked --target-dir .factory-scratch/target/retry -p ocean-tui
--bin ocean-tui version_text_identifies_the_release_and_revision` passed 1 test.
_________________________________________________________________________________
