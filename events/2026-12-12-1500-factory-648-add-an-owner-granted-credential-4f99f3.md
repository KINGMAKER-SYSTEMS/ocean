# Owner-granted, credential-scoped GitHub room reader (github_read)

- date: 2026-12-12
- time: 15:00 UTC
- agent: claude (claude sonnet)
- worktree: factory/648-add-an-owner-granted-credential-4f99f3
- type: feature
- area: ocean-daemon room tools, room profile, room agent authority (#648, part of #500)
- validation: cargo test --locked -p ocean-daemon --bin ocean-daemon -- github_read room_profile::tests room_tools::tests room_agent_authority::tests; cargo test -p ocean-agent --lib room_turn github_read_is_reserved
