# Resolve Room slots from a GitHub CLI login (#769)

- date: 2026-12-11
- time: 22:21 UTC
- agent: codex-rt (codex)
- worktree: factory/769-room-credential-slot-gh-token-ca-303ee5
- type: fix
- area: platform/ocean-os/crates/ocean-daemon

Add the fixed `gh:github.com` Room slot resolver. It uses a bounded GitHub
CLI status check outside the room-store lock and discards subprocess output.
The operator guide documents configuration for an existing login.

Validation: the focused `room_profile::tests` suite covers the profile GET
and required-slot gate with a fixture GitHub CLI and no `GH_TOKEN`.
