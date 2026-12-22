# Fix four drifted ocean-runtime tests

- worktree: factory/2206-fix-four-drifted-ocean-runtime-t-ad9273
- date: 2026-12-21
- time: 00:08 EST
- agent: ocean-antigravity
- type: test
- area: ocean-runtime (#2206)
- validation: `cargo fmt -p ocean-runtime -- --check`, `cargo test --locked -p ocean-runtime --no-fail-fast` (485 passed, fails only on frozen `bash_envelope_is_frozen_for_every_stream_shape` and `bash_capture_cap_markers_are_frozen`), and `cargo test --locked -p ocean-runtime --no-fail-fast -- --exact --skip bash_envelope_is_frozen_for_every_stream_shape --skip bash_capture_cap_markers_are_frozen` (exits 0, 485 passed, 2 filtered out).

Updated four drifted tests under `platform/ocean-os/crates/ocean-runtime` without touching product code or `tests/m2a_characterization.rs`:

- `src/capability.rs`: updated `builtin_provider_returns_all_default_tools` to assert both `code_intelligence: false` (matches `default_tools()`) and `code_intelligence: true` (matches `default_tools()` followed by `ast_edit::for_turn(PathBuf::from("/tmp"), false)`), and updated `registry_builtin_only_matches_default_tools` to use `code_intelligence: false`.
- `tests/agent_loop_e2e.rs`: updated `abrupt_eof_without_terminal_event_is_an_error` to script two truncated `MockProvider` streams, assert the error contains `"without a terminal event"`, and assert `provider.call_count() == 2`.
- `tests/hashline_wiring.rs`: updated `hashline_commit_failure_still_reports_the_files_it_wrote` to compare recorded mutation sink paths against `dir.canonicalize().unwrap().join("first.txt")` for macOS `/var` vs `/private/var`.
