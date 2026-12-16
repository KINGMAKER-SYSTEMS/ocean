# Cover exhausted Grok credit in the daemon model catalog (#1072)

worktree: factory/1072-follow-up-for-pr-953-add-a-daemo-a696e9
date: 2026-12-16
time: 00:03 UTC
agent: codex-rt (codex)
type: test
area: Ocean OS daemon model catalog

An isolated Unix fixture stubs grok models with a 402 balance error and checks
that GET /v1/models returns HTTP 200 with native_cli_status.grok set to "out of credit".

Validation from platform/ocean-os

- `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_reports_grok_out_of_credit -- --exact` passed (1 test).
- rustfmt passed for the daemon main.rs with child modules skipped.
