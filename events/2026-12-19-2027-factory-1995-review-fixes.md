worktree: factory/1995-add-isolated-temp-profile-chrome-95e631
date: 2026-12-19
time: 20:27 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
type: repair
area: ocean-browser

#1995 pre-push review: addressed all nine unique findings (the supplied list
repeated each finding). Session attachment verifies the recorded browser ID and
connects to that exact WebSocket. Seed validation excludes configured Chrome
roots and release channels, and rejects nested temporary roots before mutation.
Fresh launches preserve ephemeral-port discovery. Profile copying uses a
blocking worker whose abandoned result remains RAII-owned. Process/profile
ownership begins before CDP startup; cancellation and drop transfer cleanup to
an independent reaper that retains the profile until process exit without
blocking the dropping thread or depending on the Tokio runtime. Close aborts
and joins the owned CDP handler, preserves externally owned browsers, and shares
one cancellation-safe teardown completion across handle clones.
Updated the owning crate index. No dependency changes in this repair.
The requested `.factory-issue.md` was absent; used the supplied issue text.

Validation (from platform/ocean-os):
- `cargo test -p ocean-browser --features legacy-chromium --lib launch::tests --locked`: 15 passed.
- `cargo test -p ocean-browser --locked`: passed (inert default, zero tests).
- `cargo clippy -p ocean-browser --features legacy-chromium --tests --locked -- -D warnings`: passed.
- `cargo fmt -p ocean-browser -- --check`: passed.
Fixtures use loopback CDP and owned Unix fake-browser processes, not installed Chrome.
Workspace-wide checks remain deferred to CI under the run's focused scope.
