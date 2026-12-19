# Make ocean-tui test workspaces collision-proof (CI flake behind #1617)

- worktree: factory/1617-ocean-protocol-providers-mod-rs-619ead
- date: 2026-12-19
- time: 03:59 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1617-619ead, attempt 2)
- type: test
- area: platform/ocean-os/crates/ocean-tui/src/shell/app.rs
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui -- launch_app_gives_parallel_tests_distinct_workspaces a_live_shell_alone_does_not_shorten_the_repaint_clock idle_ticks_repaint_only_for_the_half_minute_age_refresh a_busy_turn_alone_does_not_repaint dictation_repaints_at_spinner_cadence_not_tick_rate` (5 passed, 0 failed), `cargo fmt -p ocean-tui -- --check crates/ocean-tui/src/shell/app.rs` (passed), and `cargo test --locked -p ocean-protocol --lib unterminated_stream_error` (2 passed, 0 failed).

PR #1635 CI (Build Ocean) failed `shell::app::tests::a_live_shell_alone_does_not_shorten_the_repaint_clock` with `remove_dir_all(...).unwrap()` → NotFound at app.rs:12620 — inside the `!pty.is_active()` early-return branch, so the test's scratch workspace dir did not exist. The dir comes from the `launch_app()` test helper, whose name was `ocean-tui-login-test-{pid}-{nanos}`: the test binary is one pid, so uniqueness rested entirely on the wall clock separating two parallel `launch_app()` calls. When two tests launched within one clock tick they shared a dir (`create_dir_all` is idempotent and its error was swallowed with `let _`); the faster test's cleanup deleted it, and the victim's pty spawn then failed ENOENT (cwd missing → `!is_active()`) before the `remove_dir_all` panic. The test itself predates this PR (#1043) and is untouched by it; the run merely hit the latent harness flake.

Fix, test-only, in the app.rs tests module:

- `launch_app()` now interleaves a process-local `AtomicU64` counter into the dir name (pid-counter-nanos), so names are unique per call regardless of clock granularity, and `create_dir_all(...).expect(...)` surfaces setup failures instead of deferring them to a confusing downstream NotFound.
- New `launch_app_gives_parallel_tests_distinct_workspaces` spawns eight threads through `launch_app` and asserts all workspace roots are distinct, pinning the guarantee.

The PR's own change (#1617 providers tests) is unchanged and still passes.
