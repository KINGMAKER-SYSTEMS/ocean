time: [02:49 EST] [2026-12-04] America/New_York
agent: [codex] [factory run ocean-576-db7c0b, attempt 2]
worktree: [factory/526-grantable-device-actions-for-roo-6afac4]
type: [fix]
area: [ocean-daemon]

Reconciled PR #576 with the registry and dedicated-identity SSH transport
already on main. Room actions build argv through the shared registry with
the binding's requester and reserve the cap and cooldown in the durable
ledger before calling the shared transport. A Room decision uses one
registry snapshot for validation and projection.

Validation on Rust 1.97.0 with locked cached sources: 30 focused Room
authority, route, registry, transport, and ledger tests passed. Daemon
formatting, daemon Clippy, and the locked Ocean build passed. The sandbox
blocked loopback for the full wire fixture and blocked creation of the
invalid-byte filename fixture. The focused route test verified the binding
projection when a configured device grant becomes unavailable.
