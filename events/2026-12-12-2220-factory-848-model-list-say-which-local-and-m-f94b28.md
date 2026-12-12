# Local model serving state (#848)

- worktree: factory/848-model-list-say-which-local-and-m-f94b28
- date: 2026-12-12
- time: 22:20 UTC
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS model discovery and catalog

Report load state, disk size, serving context, and unload expiry in the local
model catalog. Refresh serving state within the existing discovery budget and
annotate picker labels with any reported serving context.

Validation covers the daemon discovery and catalog fixtures, the protocol
context tests, and the provider picker fixtures.
