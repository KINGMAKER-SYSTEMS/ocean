time: 2026-12-13 14:06 EST
agent: codex
worktree: factory/946-get-v1-models-should-report-each-99c750
type: feature
area: Ocean daemon model catalog and provider authentication

Added token-free provider login pool readiness to `GET /v1/models`, reusing the provider-auth account projection for primary and backup logins across credentialed providers.
Validation: focused daemon tests passed for ready failover order, cooling status and reset seconds, credential redaction, and the existing model-catalog response contract.
