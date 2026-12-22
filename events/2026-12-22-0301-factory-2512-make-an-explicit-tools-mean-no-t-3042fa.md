# Explicit `tools = []` means no tools on named-agent turns (#2512)

- worktree: factory/2512-make-an-explicit-tools-mean-no-t-3042fa
- time: 03:01
- date: 2026-12-22
- agent: claude (claude sonnet)
- type: fix
- area: platform/ocean-os/crates (ocean-agent, ocean-daemon)

`agent.toml` `tools = []` with no `tools/` files now runs ordinary and strict
named-agent turns with tools disabled. An absent key is unchanged. Room-agent
behavior is unchanged.

Validation: `cargo test -p ocean-agent` (with `OCEAN_MODEL=fake-ok`) passed;
`cargo test -p ocean-daemon` passed apart from 8 path-boundary tests that fail
with TMPDIR under HOME and pass with `TMPDIR=/tmp`.
