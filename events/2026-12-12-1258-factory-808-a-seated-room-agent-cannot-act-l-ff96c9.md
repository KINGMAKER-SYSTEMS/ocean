# Reconcile shared Room floor levers with federated outbound tools

- date: 2026-12-12
- time: 12:58 UTC
- agent: codex-rt (codex), factory run ocean-808-ff96c9 attempt 2, rt-server-1
- worktree: factory/808-a-seated-room-agent-cannot-act-l-ff96c9
- type: conflict resolution
- area: Ocean OS Room turn tool admission (#808)

Keep federated outbound grants and admit AgentsWorld floor levers through the
same turn tool handle. The federated dispatch fixture grants both and checks
that the turn receives them without local thread voice.

Validation from `platform/ocean-os`

- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- --test-threads=1 federated_turn_offers_and_enforces_outbound_grants p4_settings_tools_and_thread_reply_resume_a_parked_run` passed both tests.
- `cargo fmt -p ocean-agent -p ocean-daemon -- --check` passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon` completed with warnings.
