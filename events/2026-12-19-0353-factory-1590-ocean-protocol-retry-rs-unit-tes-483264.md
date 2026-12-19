# Unit-test classify_status directly in ocean-protocol retry.rs (#1590)

- worktree: factory/1590-ocean-protocol-retry-rs-unit-tes-483264
- date: 2026-12-19
- time: 03:53 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1590-483264, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol --lib retry` from `platform/ocean-os`; `cargo fmt -p ocean-protocol -- --check`; `cargo clippy --locked -p ocean-protocol --lib --tests`.

Added two direct unit tests to the existing `#[cfg(test)]` module in `ocean-protocol/src/retry.rs` (no production code changes): `classify_status_marks_rate_limit_and_server_error_bounds` asserts 429 -> `RateLimited` and 500/503/599 -> `ServerError`, and `classify_status_ignores_success_client_errors_and_out_of_range` asserts 200, 400, 401, 404, 428, 430, 499 and 600 -> `None`. Previously the status classification was only exercised indirectly through `classify_response`.
