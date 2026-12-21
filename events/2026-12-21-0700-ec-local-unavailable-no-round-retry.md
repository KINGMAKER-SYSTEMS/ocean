time: 2026-12-21 07:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol + agent loop (local model routes)

A busy local model (gate wait expired) and a local model that sent nothing in
the first-token window now both end as one typed error: a 503 whose body starts
with "local model unavailable: " (`Error::is_local_unavailable`). The agent
loop's round retry skips it, so the turn goes straight to failover
(`OCEAN_LOCAL_FALLBACK`, local routes only) instead of re-sending the prompt to
the same server. Before, a busy turn waited at the gate 3 times (~3x
`OCEAN_LOCAL_GATE_WAIT_SECS` plus backoff) and a hung server got the round's
one replay (2x the first-token window, about 20 minutes, with a duplicate
request). An ordinary 503 from a server still gets the round retry.
Found by an independent review of the busy-fallback and first-token-fix commits.

Validation: `ocean-runtime` unit test
`a_busy_or_silent_local_model_is_not_retried_by_the_round` (red: busy sent 3
times; green: once, with the typed error; a plain 503 still sent 3 times).
`cargo test -p ocean-protocol` all pass (332 unit + all integration incl.
first-token shapes); `-p ocean-providers` all pass; `-p ocean-runtime` lib 354
pass. Pre-existing failures, identical on main 0a179b62: `capability::tests`
builtin_provider_returns_all_default_tools / registry_builtin_only_matches_default_tools
(`ast_grep` missing from `default_tools()`), and e2e
`abrupt_eof_without_terminal_event_is_an_error` (2/2 on main). Clippy clean on
touched crates apart from the known `prompt_capture_env.rs:51`. docs-check
PASS; `cargo check -p ocean-daemon` rc 0.
