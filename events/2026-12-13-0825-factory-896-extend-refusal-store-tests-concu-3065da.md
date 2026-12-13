# Refusal-store unreadable-file test made uid-proof

- date: 2026-12-13
- time: 08:25 UTC
- worktree: factory/896-extend-refusal-store-tests-concu-3065da
- agent: ocean-studio (ocean-studio/qwen4-uncensored:35b-a3b-q4km@studio-fast)
- type: test
- area: platform/ocean-os/crates/ocean-providers

Fix for the independent review of PR #900: `an_unreadable_store_aborts_the_update_instead_of_replacing_it` only proved the abort contract on non-root runners, because root reads a `0o000` file through DAC_OVERRIDE, `record` then merged and published successfully, and `assert!(attempt.is_err())` failed on CI. The test now asserts the recorded error instead: `expect_err` plus a root-cause check that the `std::io::Error` kind is `PermissionDenied` or `NotFound`, so the abort is verified by the kind of failure rather than by the effective uid.

Validated with `cargo test -p ocean-providers` (138 passed, 0 failed), including the targeted `unreadable` filter.
