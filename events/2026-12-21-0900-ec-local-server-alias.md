time: 2026-12-21 09:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: feature (opt-in) + test + docs
area: Ocean OS local model gate (ocean-protocol providers/openai.rs, docs/OPERATIONS.md)

New opt-in `OCEAN_LOCAL_SERVER` (`url=name,...`): URLs given one name share the
host-wide queue for each model. On the Studio, ds41u, seatC and Ollama are each
reached by two URLs (direct and relay/gateway), so today each server can get two
independent queues. Unset, nothing changes. Step 1 of the per-server gate design
note; the optional server-wide cap across models is not built.
Decided by this lane after Eric's relayed "I defer to their decisions".

Validation: `urls_named_as_one_server_share_a_gate` (two spellings → one key;
per model; unnamed, unset and empty-name unchanged). Red is compile-only (new
function). `cargo test -p ocean-protocol` all pass (336 unit + all
integration); clippy clean apart from the known prompt_capture_env.rs:51;
daemon check rc 0; docs-check PASS.
