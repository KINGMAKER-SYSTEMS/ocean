# Add scratch-based tests for temp profile preparation

- worktree: factory/2042-add-scratch-based-tests-for-temp-86a51a
- date: 2026-12-22
- time: 23:33 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: ocean-os ocean-browser `prepare_isolated_profile` (#2042, part of #2017)
- validation: `cargo test --locked -p ocean-browser --features legacy-chromium --lib launch::tests` (24 passed); `cargo test --locked -p ocean-browser --lib` (12 passed, default features); `cargo clippy --locked -p ocean-browser --features legacy-chromium -- -D warnings` clean; `cargo check --locked -p ocean-browser` clean.

Consolidated the scratch-based `#[cfg(test)]` coverage for `prepare_isolated_profile` in `launch.rs`, reusing the existing `scratch_dir()` and `seed_file()` helpers without new scratch helpers or production changes: `prepare_isolated_profile_sessions_are_unique_and_private` (unique paths under the root, 0700 mode, seed tree copied), `prepare_isolated_profile_drop_removes_directory` (drop removes the session directory, root survives), and `prepare_isolated_profile_seed_error_cleans_up` (failed seed copy errors, removes the partial destination, leaves the seed intact; skips on privileged filesystems). All are `#[cfg(unix)]` where they depend on Unix permissions.
