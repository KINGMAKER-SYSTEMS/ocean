time: [01:54 EST] [2026-12-04] America/New_York
agent: [codex] [factory run ocean-541-ac5220, attempt 1]
worktree: [factory/422-omp-ide01-attach-generation-safe-da9889]
type: [fix]
area: [ocean-runtime]

PR #541 review repair. Use the transcript boundary before deferred diagnostic
notes to reserve final synthesis and report a capped tool batch. The notes
remain in the provider transcript and in checkpoints. The write-tool
regressions both fail against the original loop and pass with the repair.

Validation from `platform/ocean-os` on macOS with Rust 1.97.0:

- `CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -j 4 -p ocean-runtime --test agent_loop_e2e --test steering` passed, 37 tests.
- `CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked --offline -j 4 -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply` passed.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo build --locked --offline -j 4 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- The edited Rust files passed rustfmt. Package and workspace format checks reported existing differences in untouched files.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo clippy --locked --offline -j 4 -p ocean-runtime --lib --test agent_loop_e2e --no-deps` passed with two existing warnings in `tools/grep.rs`. Adding `-- -D warnings` fails on those warnings.
