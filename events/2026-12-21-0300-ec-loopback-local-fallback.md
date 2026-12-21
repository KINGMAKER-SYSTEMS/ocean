time: 2026-12-21 03:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider fallback (ocean-providers)

A local server reached as `openai-compatible` on a loopback URL (`localhost`,
`127.0.0.0/8`, `::1`) is now a local route for failover: after an availability
failure it falls back only to the local routes in `OCEAN_LOCAL_FALLBACK`, never
to the hosted fallback list. Before, only `ollama`, `llama-cpp` and `mesh` were
treated as local, so a loopback `openai-compatible` turn that failed or timed
out could be re-sent, with its history, to a hosted model whenever hosted
credentials were present. Locality is taken only from the provider or a
literal loopback host, never from a hostname. Remote `openai-compatible` routes
keep the hosted policy.

Validation: new unit tests `a_loopback_openai_compatible_route_never_falls_back_to_a_hosted_model`
(127.0.0.1, localhost with trailing slash, [::1]; local fallback still applied
and still local-only; remote endpoint unchanged) and `loopback_hosts_are_recognised`
(ports, paths, userinfo, 127.8.0.1, uppercase; rejects localhost.example.com,
a tailnet IP, ::2, malformed, empty). Red before the policy change
("http://127.0.0.1:11434/v1 fell back to a hosted model"), green after.
`cargo test -p ocean-providers` all pass (188 unit + integration); clippy clean.
Found while checking the orchestration review's finding 1.
