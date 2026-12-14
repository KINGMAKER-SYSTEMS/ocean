time: 2026-12-14 21:33 UTC
agent: codex-rt (codex)
worktree: factory/1065-restart-the-idle-local-daemon-af-638f23
type: fix
area: Ocean OS npm distribution

The npm updater compares full build revisions, waits for verified idle, and
restarts the installed sibling or promotes the release through the named
service. Failed supervised health verification restores the previous link.
The release staging patch carries the helper and revision metadata.

Validation: Bash syntax, staged npm/Bun smoke, source and package updater
fixtures, and git apply --check for the release handoff.
