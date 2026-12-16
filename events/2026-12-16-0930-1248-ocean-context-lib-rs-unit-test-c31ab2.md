# ocean-context lib.rs reverify / baseline tests (#1248)

- worktree: factory/1248-ocean-context-lib-rs-unit-test-r-c31ab2
- date: 2026-12-16
- time: 09:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: platform/ocean-os/crates/ocean-context/src/lib.rs

Added a `tests` module driven by an in-memory fake `Resolver` (no git, no
network). It covers every `Baseline` variant in `resolve_stamping_baseline`
(sig_hash stamped only on `Stamped`; `Unattestable` -> Dead and
`Unparseable` -> Unresolvable, both birth_unattestable), the skipped probe for
an empty birth commit, non-symbol and already-seeded anchors, reverify's
Resolves > Renamed > Stale > Dead > Unresolvable ranking, and the sibling
exclusion (attesting anchor keeps its verdict next to an Unattestable
sibling; a lone Unattestable stays Dead; Dead beats Unresolvable). Production
code is unchanged.

Validation: `cargo test -p ocean-context --lib` (88 passed).
