# Unit-test bind_spec per OAuth provider

- worktree: factory/2323-ocean-oauth-providers-rs-unit-te-72cbc3
- date: 2026-12-21
- time: 20:00 local
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5), AgentsWorld run ocean-2323-72cbc3
- type: test
- area: platform/ocean-os/crates/ocean-oauth/src/providers.rs (tests module)
- validation: `cargo test --locked -p ocean-oauth bind_spec`

Adds four tests asserting every BindSpec field for Claude, Codex and ChatGptPlan, plus the invariant that a fixed redirect URI forbids fallback and contains its port and callback path. No production code changed.
