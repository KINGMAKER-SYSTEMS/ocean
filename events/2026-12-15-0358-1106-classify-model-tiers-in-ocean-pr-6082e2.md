time: 2026-12-15 03:58 UTC
agent: codex-rt (codex)
worktree: factory/1106-classify-model-tiers-in-ocean-pr-6082e2
type: feature
area: Ocean OS model catalog and picker (#1106)

Classified model tiers by provider and exact wire id. Both /v1/models routes
and picker entries expose the lowercase tier, including account and discovery
rows. Compatibility fixtures check that ignoring tier preserves the catalog.

Validation from platform/ocean-os:
- cargo test -p ocean-providers (153 passed)
- cargo test -p ocean-daemon model_catalog (16 passed)
- cargo test -p ocean-daemon model_picker (4 passed)
- rustfmt --check on changed Rust files and git diff --check passed.
