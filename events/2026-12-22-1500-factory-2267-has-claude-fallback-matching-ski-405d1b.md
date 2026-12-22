# Skip local loopback routes in has_claude_fallback_matching

- worktree: factory/2267-has-claude-fallback-matching-ski-405d1b
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: ocean-os ocean-providers, ocean-agent (#2267)
- validation: `cargo test --locked -p ocean-providers --test claude_fallback_matching`; `cargo check --locked -p ocean-agent --tests`; rustfmt.

`has_claude_fallback` and `has_claude_fallback_matching` now take the primary `ModelSelection` and return false for any `is_local_selection` route, so a loopback `openai-compatible` primary (oMLX, llama.cpp) no longer starts a Claude OAuth refresh. Hosted primaries behave as before.
