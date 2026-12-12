# Honor outbound grants on federated room turns

- date: 2026-12-12
- time: 12:43 UTC
- worktree: factory/811-room-grants-file-issue-room-post-528752
- agent: codex-rt (codex), factory run ocean-811-528752 attempt 1
- type: fix
- area: Ocean OS daemon room authorization (#811)

Federated turns load the existing grant-bound outbound tools on the agent's
daemon. Thread voice remains local and federated replies use the outbox.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-daemon --bin ocean-daemon persistent_rooms::tests:: -- --test-threads=1` passed 133 tests, including the new federated fixture.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon room_tools::tests:: -- --test-threads=1` passed seven tests.
- `cargo fmt -p ocean-daemon --check` passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps` passed with warnings in existing code.

Hosted Ocean CI runs when AgentsWorld opens the PR.
