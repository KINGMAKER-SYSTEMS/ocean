worktree: factory/1995-add-isolated-temp-profile-chrome-95e631
date: 2026-12-19
time: 20:11 UTC
agent: ocean-codex
type: feature
area: ocean-browser

#1995 adds legacy-feature-only isolated Chrome sessions with unique RAII
profiles, dedicated seed copies excluding runtime artifacts and symlinks,
standard everyday-profile rejection, headless extension suppression, per-profile
CDP attachment, and explicit process/profile teardown shared across handle clones.
Existing attach-first launch APIs remain available. Closed handles reject page
operations and report not alive. Drop and cancelled/failed launch cleanup are
covered with fake-browser process tests; no installed Chrome is launched.
Updated the owning crate index and workspace lockfile for the test-only WebSocket
fixture dependency.

Validation (from platform/ocean-os):
- `cargo test -p ocean-browser --features legacy-chromium`: 24 passed; two existing live-browser smoke tests ignored.
- `cargo test -p ocean-browser`: passed (inert default feature, zero tests).
- `cargo clippy -p ocean-browser --features legacy-chromium -- -D warnings`: passed.
- `cargo clippy -p ocean-browser --features legacy-chromium --tests -- -D warnings`: passed.
- `cargo fmt -p ocean-browser -- --check`: passed.
- Default normal dependency tree contains no chromiumoxide; `git diff --check` passed.
Workspace-wide checks are deferred to CI under this run's package-only scope.
