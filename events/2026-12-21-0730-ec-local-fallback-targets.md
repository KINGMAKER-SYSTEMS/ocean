time: 2026-12-21 07:30 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider fallback (ocean-providers)

Two follow-ups from an independent review of the loopback-locality commit:
1. A server on the same machine reached as `openai-compatible` (oMLX,
   llama.cpp) can now be an `OCEAN_LOCAL_FALLBACK` target. Before, entries were
   filtered by provider id only, so such a backup was silently dropped. A
   remote `openai-compatible` entry is still refused (hosted).
2. The login-hub branch of failover no longer lets a local route reach the
   hosted fallback list.
Not changed: `has_claude_fallback_matching` still decides by provider id; for a
loopback openai-compatible primary it can trigger a needless Claude token
refresh, but sends no turn history. Changing it touches ocean-agent callers.

Validation: `a_loopback_openai_compatible_server_can_be_a_local_fallback_target`
(red: backup dropped; green: kept, remote refused) and
`a_local_route_with_a_login_hub_still_never_falls_back_to_a_hosted_model`
(red: hosted candidates returned; green: none). `cargo test -p ocean-providers`
all pass (190 unit + integration); clippy clean; `ocean-agent --lib` 520 pass,
2 pre-existing k3 catalog failures (same on main); ocean-agent and daemon
compile; docs-check PASS.
