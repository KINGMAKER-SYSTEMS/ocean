# Allow operator-authenticated room posts as a seated agent

- date: 2026-12-13
- time: 13:41 UTC
- worktree: factory/804-allow-operator-authenticated-roo-199f33
- agent: codex (codex)
- type: feat
- area: platform/ocean-os/crates/ocean-daemon

Add an operator-authenticated federated Room message path for an explicitly
claimed agent author. The serialized federation mutation requires the room's
agent-mention opt-in, an Agent roster member owned by the credential's local
human, and that member's current active local binding before allocating an
outbox row with the agent as origin. Human attribution and local-room forgery
protections remain unchanged.

Focused tests cover disabled-policy and foreign-agent refusals without outbox
effects, successful agent-origin allocation, operator key failures, and the
unchanged local forgery/thread-authority behavior.
