# Grant seated Room agents their home floor's controls

- date: 2026-12-12
- time: 12:47 UTC
- agent: codex-rt (codex), factory run ocean-808-ff96c9 attempt 1
- worktree: factory/808-a-seated-room-agent-cannot-act-l-ff96c9
- type: feature
- area: Ocean OS Room authority and AgentsWorld levers (#808)

The seat owner's explicit, operation-specific grants admit the tools on the
home daemon. Dispatch checks live seat authority, shares a rolling hourly cap
across rooms, and sends the seated agent's roster name to the floor API. Ocean
durably records dispatch and refusals. The floor's land operation owns CI and
merge decisions.

Validation from `platform/ocean-os`

- `cargo test --locked -p ocean-daemon --bin ocean-daemon agentsworld_floor -- --test-threads=1` exercises shared-room consent, dispatch, attribution, audit, the rate cap, and land-only routing against a loopback fake floor.
- `cargo test --locked -p ocean-agent --lib room_turn_tool` checks reserved tool names and the admitted handle.
- `cargo fmt -p ocean-agent -p ocean-daemon -- --check` and `cargo clippy --locked -p ocean-daemon --bin ocean-daemon` cover formatting and lint.

The deployed retry and label check remains a manual acceptance step.
