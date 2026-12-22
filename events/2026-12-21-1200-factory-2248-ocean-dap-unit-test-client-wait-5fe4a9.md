# Unit-test Client::wait_initialized and Client::stopped in ocean-dap

- worktree: factory/2248-ocean-dap-unit-test-client-wait-5fe4a9
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-dap tests (#2248)
- validation: `cargo test --locked -p ocean-dap --test wait_initialized_stopped`; `cargo clippy --locked -p ocean-dap --test wait_initialized_stopped -- -D warnings`; `cargo fmt -p ocean-dap --check`.

Adds tests/wait_initialized_stopped.rs driving a Client over a duplex pair: wait_initialized Ok/Rejected/Ended and stopped Ok/continued-clears/Ended.
