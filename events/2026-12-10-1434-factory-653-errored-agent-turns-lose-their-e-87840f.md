# Preserve terminal agent turn errors (#653)

- date: 2026-12-10
- time: 14:34 UTC
- agent: codex (codex) on rt-server-1
- worktree: factory/653-errored-agent-turns-lose-their-e-87840f
- type: fix
- area: platform/ocean-os/crates/ocean-agent, ocean-core, ocean-daemon

## Change

Address the valid PR #658 devlog finding: document the terminal failure
contract in the owning crate devlogs and workspace index. The previous
fallback in agent stderr did not solve the missing error key. Publish the
terminal failure under the additive optional `RequestStatus.error` field
while retaining the existing message and terminal/cancellation precedence.
Session detail projects the retained terminal message; durable storage keeps
its body-free classification, including the HTTP status through retry
exhaustion. No raw provider bodies are added to persisted sessions.

## Validation

From platform/ocean-os, using the factory scratch directories:

- `cargo test --locked -p ocean-daemon --test terminal_provider_error` — passed
  (1 test, 2 scenarios). An isolated daemon uses a loopback GLM endpoint that
  returns 429/code 1302 three times or stalls past a one-second round timeout.
  GET /v1/requests reports the actual terminal error for the acknowledged
  turn; GET /v1/sessions/{id} reports the same live error; persisted session
  files contain only the body-free classification.
- `cargo test --locked -p ocean-core request_status_error_is_additive_and_optional` — passed (1).
- `cargo test --locked -p ocean-agent --lib failed_turn_reports_usage_for_the_rounds_that_completed` — passed (1).
- `cargo test --locked -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply` — passed (1).
- `cargo fmt -p ocean-agent -p ocean-core -p ocean-daemon -- --check` — passed.
- `cargo clippy --locked --no-deps -p ocean-agent -p ocean-core -p ocean-daemon --lib --bin ocean-daemon --test terminal_provider_error` — passed with existing warnings.
- `cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` — passed.
- The daemon binary unit-test target has pre-existing compile errors in
  room_tools.rs (integer arguments where Option<u64> is required and a
  non-move closure borrowing captured data). Left these unrelated fixtures
  unchanged; the integration target above runs the actual daemon instead.

No dependency, lockfile, workflow, frozen ledger, or live deployment changes.
AgentsWorld owns committing and publishing this working copy.
