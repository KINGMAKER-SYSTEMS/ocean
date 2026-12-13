# Unit-test observatory domain helpers

worktree: factory/906-unit-test-ocean-surface-ui-obser-294ec3 @ 44cdf30f
date: 2026-12-13
time: 05:03 UTC
agent: ocean-glm (Ocean glm/glm-5.4)
type: test
area: apps/ocean-surface (observatory domain)

## What

Added a `#[cfg(test)] mod tests` to
`apps/ocean-surface/crates/ocean-surface-ui/src/observatory/domain.rs` covering:
`parse_cursor` (valid, empty, malformed, negative, overflow), `short_id`
(empty, short, exact 10 chars, long, multibyte chars), every variant of
`ExecutionPhase`, `AttentionPriority` and `IntegrityState` (`label`,
`is_terminal`, `veils_floor`), and `active_count`/`running_count`/
`needs_animation` on an empty state, an all-terminal state and a mixed state
(running + waiting-on-permission + active tool + terminal), plus
`needs_animation` requiring `IntegrityState::Live`.

## Validation

`cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui
observatory::domain` — 10 new tests pass. `rustfmt --check` clean on the
file. No non-test code changed.
