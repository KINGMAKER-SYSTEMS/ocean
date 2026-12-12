date: 2026-12-12
time: 18:47 UTC
agent: Foreman sub-thread (Claude, Ocean czar), Risings Mac mini
type: fix
area: ocean-runtime agent loop provider-round deadlines and replay; ocean-agent env wiring
worktree: fix/833-round-idle-timeout
validation: `cargo test -p ocean-runtime` agent_loop (35), round_retry (7), agent_loop_e2e (33) passed, incl. new paused-time tests (400s trickle finishes; silence, EOF and transport drop mid-reply replay once with the tool round intact; second stall/drop fails naming the cause; ceiling still bounds an endless stream); `cargo test -p ocean-daemon --test terminal_provider_error` passed; new ocean-agent env/status tests passed; `cargo fmt` clean; clippy adds no warnings. Pre-existing local-only failures (ast_grep tool list, bash envelope, catalog/credential tests) are unrelated.

Closes #833. Provider rounds were bounded by one 300s total deadline, so slow GLM replies still streaming at 300s failed the whole turn, and a stream dropped mid-reply ended it too. Now a round has a 180s idle limit plus a 1800s ceiling (env `OCEAN_PROVIDER_ROUND_IDLE_SECS` / `OCEAN_PROVIDER_ROUND_TIMEOUT_SECS`, each with an optional `_<PROVIDER>` override). A stalled, over-ceiling or dropped round is replayed once from the transcript, discarding its partial output; errors name `stalled`, `total ceiling` or `dropped mid-reply`.
