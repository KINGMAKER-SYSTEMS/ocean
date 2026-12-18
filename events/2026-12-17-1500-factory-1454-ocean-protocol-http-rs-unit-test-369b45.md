# Unit-test parse_positive_secs in ocean-protocol http.rs (#1454)

- worktree: factory/1454-ocean-protocol-http-rs-unit-test-369b45
- date: 2026-12-17
- time: 15:00 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol parse_positive_secs`
  from platform/ocean-os (1 passed: the new test, 280 filtered); `cargo fmt
  --check -p ocean-protocol` clean; `cargo clippy --locked -p ocean-protocol
  --tests` clean.

Added one test, `parse_positive_secs_rejects_non_positive_junk_and_fractions`,
to the existing `#[cfg(test)]` module of `ocean-protocol/src/http.rs`, calling
`parse_positive_secs` directly on the env-override shapes: None, empty, "0",
"-5", "abc" and "1.5" all return None (so a bad override can never give the
provider HTTP clients a zero timeout); "30" gives 30s, "  45 \n" trims to 45s,
and "18446744073709551615" gives `Duration::from_secs(u64::MAX)` without
overflow. No production lines changed.