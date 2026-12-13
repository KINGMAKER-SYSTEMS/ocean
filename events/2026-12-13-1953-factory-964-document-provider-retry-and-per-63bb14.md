time: 2026-12-13 19:53 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
worktree: factory/964-document-provider-retry-and-per-63bb14
type: docs
area: Ocean OS runtime operator documentation

Documented HTTP request-helper retry knobs (`OCEAN_RETRY_MAX_ATTEMPTS`,
`OCEAN_RETRY_BASE_BACKOFF_MS`, `OCEAN_RETRY_MAX_BACKOFF_MS` — defaults `3` /
`500` / `60000`, `u64` non-negative integer startup validation in
`startup.rs`, effective `max_delay` capping on `Retry-After` waits when
`OCEAN_RETRY_MAX_BACKOFF_MS` is below `OCEAN_RETRY_BASE_BACKOFF_MS`, and
`OCEAN_RETRY_MAX_ATTEMPTS=1` scoping), quota-exhausted `429` HTTP
request-helper retry skipping (distinct from `agent_loop.rs` round replays),
per-attempt round timeout ceilings (`[provider_round_timeout_secs]`
`"<provider>/<model>"` and `<provider>` keys, zero-value `ocean.toml` fallback
behavior, `OCEAN_PROVIDER_ROUND_TIMEOUT_SECS` and `OCEAN_TURN_TIMEOUT_SECS`
fallbacks, and `1800`s / `7200`s defaults), and streaming transport deadlines
(`OCEAN_PROVIDER_CONNECT_SECS` and `OCEAN_PROVIDER_STALL_SECS`, including the
open-native-command idle-timer exception in `agent_loop.rs`) in
`platform/ocean-os/docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md`. Added a commented
`[provider_round_timeout_secs]` example to
`platform/ocean-os/docs/ocean.toml.example` and updated
`platform/ocean-os/docs/AGENTS.md`.

Validation: acceptance `grep -n "OCEAN_RETRY_MAX_ATTEMPTS\|provider_round_timeout_secs"`
matched both target docs with defaults verified against
`crates/ocean-protocol/src/retry.rs` (`3` / `500` / `60000`),
`ocean.toml.example` parsed cleanly as TOML, `git diff --check` passed, and
`cargo xtask docs-check` passed (32 packages, 182 active Markdown files, 261
local links).
