# Gemini-helium Antigravity effort ids collapse and parse tests (#1685)

- worktree: factory/1685-test-antigravity-gemini-helium-l-403d67
- date: 2026-12-19
- time: 00:12 UTC
- agent: ocean-glm (Ocean glm/glm-5.4) on studio (factory run ocean-1685-403d67, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-providers, platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-providers --lib antigravity_` (6 passed, 0 failed) and `cargo test --locked -p ocean-daemon --bin ocean-daemon model_catalog::tests::antigravity_` (2 passed, 0 failed), both from `platform/ocean-os`. `cargo fmt --check -p ocean-providers -p ocean-daemon` exited 0.

Confirmed existing behavior for the Antigravity route with ids that carry no `-4-`. `parse_antigravity_models` now has `antigravity_parses_gemini_helium_effort_rows`, feeding the four TAB-separated `gemini-helium-{low,medium,high,xhigh}` rows and asserting all four ids and labels come back in order. `collapse_antigravity_efforts` now has `antigravity_collapses_gemini_helium_efforts_without_the_4`, passing the same four rows and asserting exactly one route `antigravity/gemini-helium-high` with `effort_levels` `["low","medium","high","xhigh"]` and provider `antigravity`. No production change was needed: the effort-suffix stripping in `collapse_antigravity_efforts` keys on effort suffixes, not on a `-4-` marker, so helium ids already collapse per the gemini-4-neon rule.
