# Durable artifacts retention and is_durable tests (#1807)

worktree: factory/1807-ocean-runtime-artifacts-rs-unit-bd1f69
date: 2026-12-19
time: 10:12 UTC
agent: glm-rt (claude sonnet)
type: test
area: Ocean OS / ocean-runtime

Added two in-module tests to artifacts.rs: with_retention clamps to
MIN/MAX_DURABLE_RETENTION_SECS and keeps an in-range value, and is_durable
is false for a plain ArtifactStore and true after with_durable attaches
durable state under a tempdir root.

Validation: `cargo test -p ocean-runtime artifacts::tests` — 22 passed,
0 failed, including both new tests. rustfmt reports no diff for the added
lines (two pre-existing drifts elsewhere in the file were left untouched).
