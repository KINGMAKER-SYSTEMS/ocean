# Unit-test has_daily_quota_violation in ocean-protocol google.rs (#1468)

- worktree: factory/1468-ocean-protocol-google-rs-unit-te-f7dc3b
- date: 2026-12-17
- time: 15:31 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol has_daily_quota_violation`
  (1 passed), run from platform/ocean-os; `cargo fmt -p ocean-protocol -- --check`
  clean; `cargo clippy --locked -p ocean-protocol --tests` clean.

Added a table test `has_daily_quota_violation_matches_daily_free_tier_quota_ids`
to the existing `#[cfg(test)]` module of
`ocean-protocol/src/providers/google.rs`, calling `has_daily_quota_violation`
directly on bodies with one detail and a single violation: code 429 +
status RESOURCE_EXHAUSTED + `GenerateRequestsPerDayPerProjectPerModel-FreeTier`
or `GenerateContentInputTokensPerModelPerDay-FreeTier` under the
`type.googleapis.com/google.rpc.QuotaFailure` @type return true; the
per-minute quotaId, code 503, status `UNAVAILABLE`, a `google.rpc.RetryInfo`
detail @type, a body with no `details` key, and a non-JSON body all return
false. No production lines changed.
