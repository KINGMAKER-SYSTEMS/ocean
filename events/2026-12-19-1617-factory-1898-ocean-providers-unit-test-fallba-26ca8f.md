# fallback_candidates_for_matching unit tests (#1898)

- worktree: factory/1898-ocean-providers-unit-test-fallba-26ca8f
- date: 2026-12-19
- time: 16:17 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-providers

Added direct test-only coverage for `fallback_candidates_for_matching` in a
new `tests/fallback_matching.rs`: an all-rejecting permit returns no
candidates on both the hosted and local paths, a permit rejecting one model
still returns an allowed model from the same alternate provider (filtering
before dedupe), a local failure without `OCEAN_LOCAL_FALLBACK` returns
nothing even with a ready hosted fallback, and the local-fallback list
resolves only its non-empty aliases. All values are injected through
`ProviderEnv`; no process env mutation, network, or machine config.

Validation: `cargo test -p ocean-providers --test fallback_matching` passed.
