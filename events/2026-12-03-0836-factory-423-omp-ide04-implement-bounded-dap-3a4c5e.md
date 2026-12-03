time: [08:36 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-423-3a4c5e, attempt 4]
worktree: [factory/423-omp-ide04-implement-bounded-dap-3a4c5e]
type: [review fix]
area: [ocean-daemon] [OMP IDE04] [HTTP discovery]

Advertise the registered `POST /v1/debug/{operation}` in `GET /` and the
operator guide. Update the total route baseline to 152 and exercise the live
discovery response in the router contract test.

Validation from `platform/ocean-os`:

- `cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon router_contract -- --test-threads=1` passed eight tests.
- `cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon banner_routes -- --test-threads=1` passed three tests.
- `cargo build --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon` and `./target/debug/xtask docs-check` passed.
- `cargo fmt --all -- --check` reported existing formatting differences.
- `cargo clippy --locked --offline -j 4 -p ocean-daemon --all-targets -- -D warnings` failed on existing documentation indentation in `ocean-hashline/src/snapshot.rs`.
- `cargo clippy --locked --offline -j 4 -p ocean-daemon --all-targets --no-deps` completed with warnings outside the changed lines.
