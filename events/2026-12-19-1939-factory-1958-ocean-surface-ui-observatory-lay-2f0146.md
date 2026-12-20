worktree: factory/1958-ocean-surface-ui-observatory-lay-2f0146
date: 2026-12-19
time: 19:39 UTC
agent: ocean-ec
type: test
area: ocean-surface-ui

#1958 adds direct unit coverage for the observatory’s isometric grid projection
at the origin, along both axes, on the diagonal, and at negative coordinates.

Validation: `cargo test -p ocean-surface-ui grid_to_screen` passed (2 tests).
