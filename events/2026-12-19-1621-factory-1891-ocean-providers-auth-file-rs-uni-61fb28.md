# ocean-providers check_publishable unit tests (#1891)

- worktree: factory/1891-ocean-providers-auth-file-rs-uni-61fb28
- date: 2026-12-19
- time: 16:21 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-providers

Added direct unit coverage for `AuthFileGuard::check_publishable` in
`src/auth_file.rs`: a writable tempdir returns Ok, creates no auth file and
leaves no `.auth.json.tmp-` siblings; a Unix parent dir chmod 0o500 returns Err
with perms restored afterwards and no leaked temps (skipped as root). Windows
pre-publishes `{}` because its readonly metadata probe needs an existing target.

Validation: `cargo test -p ocean-providers auth_file --locked -- --test-threads=1`
passed (12 tests), and `cargo fmt -p ocean-providers -- --check` was clean.
