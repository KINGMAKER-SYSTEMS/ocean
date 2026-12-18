# Unit-test canonical_key in ocean-hashline snapshot.rs (#1598)

- worktree: factory/1598-ocean-hashline-snapshot-rs-unit-d6dd1b
- date: 2026-12-18
- time: 05:15 EST
- agent: glm-studio (factory run ocean-1598-d6dd1b, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-hashline
- validation: `cargo test --locked -p ocean-hashline --lib snapshot` (9 passed,
  3 new) from platform/ocean-os; `cargo fmt -p ocean-hashline -- --check` and
  `cargo clippy --locked -p ocean-hashline --lib -- -D warnings` clean.

Three tests in snapshot.rs's `#[cfg(test)]` module now call `canonical_key`
directly, using a unique scratch dir under the system temp dir (the ocean-oauth
store fixture pattern, so no new dev-dependency): a symlink and its target file
give equal keys (`#[cfg(unix)]`); a `sub/../file.rs` spelling equals the direct
path and resolves to a key with no `..` components; a nonexistent path falls
back to `PathBuf::from(path)` unchanged. Test-only change; no production edits.
