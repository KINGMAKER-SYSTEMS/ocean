# Test Client::request and Client::send_disconnect directly

- worktree: factory/2098-ocean-dap-unit-test-client-reque-1f67c8
- date: 2026-12-20
- time: 14:00 EST
- agent: ocean-claude
- type: test
- area: ocean-dap (#2098)
- validation: `rustfmt --check` and `cargo clippy --locked -p ocean-dap --test client_request_disconnect -- -D warnings` clean; `cargo test --locked -p ocean-dap --test client_request_disconnect` passed (3 tests).

New tests/client_request_disconnect.rs drives Client::request over tokio duplex pairs (success body, success:false to Error::Rejected) and checks send_disconnect writes one Content-Length-framed disconnect request with the matching terminateDebuggee and returns without a reply.
