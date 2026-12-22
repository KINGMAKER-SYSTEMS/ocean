# Fix login_hub healthy test sharing a process-wide probe cache

- worktree: factory/2590-fix-red-checks-on-main-build-bui-51185a
- time: 10:47 CST
- date: 2026-12-22
- agent: claude
- type: fix (test isolation)
- area: platform/ocean-os/crates/ocean-providers/src/login_hub.rs
- validation: `cargo test -p ocean-providers --lib login_hub` (5 passed)

Issue KINGMAKER-SYSTEMS/ocean#2590: `main` Build Ocean failed on
`login_hub::tests::healthy_true_on_200_and_probes_health_path`. The probe
cache was a process-wide static keyed only by URL, so a result cached by one
test could answer another test's probe. Production `healthy()` now delegates
to `healthy_with_cache(cache, url)`, and each test owns a fresh cache.
Not reproduced locally: the login_hub tests passed 60/60 in isolated runs.
