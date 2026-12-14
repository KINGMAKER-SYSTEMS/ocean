time: 2026-12-14 00:16 UTC
agent: claude
worktree: fix/models-report-agent-fallback
type: bug-report
area: backend

`GET /v1/models` now carries `agent_fallback: true`. The daemon has enforced an
agent package's `fallback` allowlist since #952, but nothing in its API said so.
AgentsWorld reads that key before every Foreman turn and refuses the turn when it
is missing, so Foreman was down on a daemon that already had the feature. The
two tests that pin the response's top-level keys now expect the ninth key, and
the daemon devlog records it.
Validation: `cargo fmt -p ocean-daemon -- --check` exit 0; `cargo test --locked
-p ocean-daemon model_catalog_list` 4 passed, 0 failed.
_________________________________________________________________________________
