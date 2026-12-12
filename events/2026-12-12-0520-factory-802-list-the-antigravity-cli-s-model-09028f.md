# Discover Antigravity models for the picker

- date: 2026-12-12
- time: 05:20 UTC
- agent: codex-rt (codex)
- worktree: factory/802-list-the-antigravity-cli-s-model-09028f
- type: feature
- area: Ocean OS native CLI discovery and daemon model catalog (#802)

The daemon adds signed-in Antigravity models to both picker lists and to
valid-ID errors. Discovery uses the bounded runner for `agy models` and
caches results per executable and HOME. The bundled default stays available
in the catalog with its CLI readiness status.

Validation: 10 native CLI provider tests and 11 daemon model catalog tests
passed. Temporary PATH fixtures verified the labels, signed-out and missing
fallbacks, and reuse of the model listing across requests. Formatting passed
for both changed crates. Workspace formatting flagged existing differences
in ocean-hashline and ocean-oauth. Strict workspace Clippy reported three
existing needless-borrow errors in provider model normalization.
Targeted Clippy completed with existing warnings.
