# Unit-test OCEAN_ASSISTANTS_DIR and OCEAN_LONGHOUSE_URL boot validation (#1382)

- worktree: factory/1382-ocean-daemon-startup-rs-test-oce-838951
- date: 2026-12-17
- time: 11:13 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon startup::tests:: -- --test-threads=1` — 30 passed, 0 failed

Added four tests to `startup.rs`'s test module covering the two boot
validators it previously never exercised: `validate_assistants_dir`
(`OCEAN_ASSISTANTS_DIR` set to an existing regular file is fatal naming the
variable and its reason; a temp directory and a not-yet-created path both
boot) and `validate_longhouse`'s URL shape check (`OCEAN_LONGHOUSE_URL`
`ftp://` scheme is fatal naming the variable; `https://lh.example` and
`wss://lh.example` both boot). The tests follow `bad_livekit_url_is_fatal` /
`wss_livekit_url_is_ok`: process env guard, `TestEnvRestore::capture`,
`clear_all()` and `tempfile` fixtures. No production lines changed.