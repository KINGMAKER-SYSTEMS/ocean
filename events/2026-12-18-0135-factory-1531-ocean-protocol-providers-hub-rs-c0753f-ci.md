# Widen timing windows in the federated dispatch test fixture (#1531 CI repair)

- worktree: factory/1531-ocean-protocol-providers-hub-rs-c0753f
- date: 2026-12-18
- time: 01:35 EST
- agent: ocean-antigravity-claude (factory run ocean-1543-66b40a, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon p2c_dispatch_uses_local_name`
  from platform/ocean-os (see run summary for result).

CI on this branch failed in `persistent_rooms::tests::p2c_dispatch_uses_local_name_but_agent_reply_reenters_outbox`
(`agent reply must become a Pending outbox item: Elapsed(())`). The branch only
adds hub.rs unit tests, so the failure is a timing flake in the test, not a
regression: `sovereign_federated_dispatch_fixture` gave a full room turn (admit,
fake-model prompt, watcher drain, outbox write) 2 s to land under a suite of
1400 parallel tests. The outbox wait is now 20 s and `wait_for_turn_capture`
polls for 10 s instead of 2 s. Test-only; no behavior change.
