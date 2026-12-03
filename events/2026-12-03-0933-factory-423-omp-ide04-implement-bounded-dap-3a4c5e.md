time: [09:33 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-423-3a4c5e, attempt 6]
worktree: [factory/423-omp-ide04-implement-bounded-dap-3a4c5e]
type: [review fix]
area: [ocean-daemon] [OMP IDE04] [adapter shutdown]

Address PR #540's remaining finding for issue #423. Graceful daemon shutdown
waits up to three seconds for the debug-session slot after the HTTP listeners
drain and before the supervised turn drain can exit the process. The adapter
task holds the slot through process teardown even if its HTTP caller disconnects.

Validation covers the caller-abort fixture, which confirms that the shutdown
wait stays pending while the session owns its slot and returns after the
fixture receives disconnect and the slot is free. The focused adapter tests
also exercise Unix process-group cleanup with a fixture helper.

Validation from `platform/ocean-os` on macOS arm64:

- `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon debug_adapter::tests:: -- --test-threads=1` passed all four tests.
- `CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --offline -j 4 -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp` passed.
- `git diff --check` and `./target/debug/xtask docs-check` passed. Workspace rustfmt reported the same formatting differences as HEAD.
- Strict Clippy stopped on existing doc indentation warnings in `ocean-hashline/src/snapshot.rs`.
- `CARGO_PROFILE_DEV_DEBUG=0 cargo clippy --locked --offline -j 4 -p ocean-daemon --all-targets --no-deps` completed with warnings outside the changed lines.
- The sandbox denied a loopback bind for a separate daemon smoke test.
