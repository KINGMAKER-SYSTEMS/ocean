time: 2026-12-14 21:52 UTC
agent: codex-rt (codex)
worktree: factory/1012-ocean-update-keeps-itself-schedu-6b37d3
type: feature
area: Ocean OS npm distribution and onboarding

The package updater installs one per-user schedule on macOS or Linux.
Automatic runs log actionable outcomes and skip reinstalling a current
package while retaining daemon retries. The source LaunchAgent keeps daemon
ownership, and onboarding invokes the verified package updater after writing
host identity.

Validation: Bash syntax, 17 updater fixtures, 22 onboarding fixtures, staged
npm package smoke with fixture binaries and inventory, systemd unit verification,
and git diff --check.
