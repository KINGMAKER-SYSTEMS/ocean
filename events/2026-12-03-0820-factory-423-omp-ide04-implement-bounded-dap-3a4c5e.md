time: [08:20 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-423-3a4c5e, attempt 2]
worktree: [factory/423-omp-ide04-implement-bounded-dap-3a4c5e]
type: [implementation]
area: [ocean-daemon] [ocean-dap] [OMP IDE04]

Issue #423 adds operator-authenticated, loopback-only DAP launch and attach
stack snapshots. Startup profiles opt in to a fixed stdio adapter and target.
The daemon holds one session slot through cancellation and subprocess cleanup.
The reusable client bounds framing, pending requests, deadlines, and output.
The [Oh My Pi notice](../platform/ocean-os/NOTICE.md#oh-my-pi) records the pinned
design and protocol references.

Verification from `platform/ocean-os`:

- `cargo test --locked --offline -j 4 -p ocean-dap --lib` passed four fake-adapter tests.
- `cargo test --locked --offline -j 4 -p ocean-daemon --bin ocean-daemon debug_adapter::tests:: -- --test-threads=1` passed three router tests using a fake stdio subprocess. The fixture never starts or attaches to a debug target.
- `cargo clippy --locked --offline -j 4 -p ocean-dap --all-targets -- -D warnings` passed.
- `cargo build --locked --offline -j 4 -p ocean-daemon` and `cargo run --locked --offline -j 4 -p xtask -- docs-check` passed.
- Scoped rustfmt and `git diff --check` passed. Package format check reported the pre-existing formatting difference in the model-list test. Strict daemon Clippy reported findings in the existing project registry, local model discovery, Room attachments, and Room summary code.

AgentsWorld owns publication and hosted CI. Independent review, real-adapter
rollout, and interactive client integration are pending.
