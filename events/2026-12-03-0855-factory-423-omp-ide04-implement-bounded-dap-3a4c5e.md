time: [08:55 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-423-3a4c5e, attempt 5]
worktree: [factory/423-omp-ide04-implement-bounded-dap-3a4c5e]
type: [review fix]
area: [ocean-daemon] [OMP IDE04] [adapter lifecycle]

Address PR #540's finding for issue #423. Observe adapter exit on Linux and
macOS without reaping the leader. On Unix, signal the owned process group before
reaping the leader after disconnect handling. The regression fixture crashes
the adapter while a helper holds both output pipes open and checks that the
helper's file lock is released and the slot becomes available.

Validation from `platform/ocean-os` on macOS arm64:

- Before the fix, the new regression failed because the fixture helper survived
  adapter teardown.
- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon debug_adapter::tests:: -- --test-threads=1` passed all four adapter route tests.
- `CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --offline -j 4 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- Changed-file rustfmt, `git diff --check`, and `./target/debug/xtask docs-check` passed.
- `cargo fmt --all -- --check` reported existing differences outside the changed file.
- `cargo clippy --locked --offline -j 4 -p ocean-daemon --all-targets -- -D warnings` failed on existing documentation indentation in `ocean-hashline/src/snapshot.rs`.
- `cargo clippy --locked --offline -j 4 -p ocean-daemon --all-targets --no-deps` completed with warnings outside the adapter code.
