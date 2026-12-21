time: 2026-12-21 11:30 UTC
date: 2026-12-21
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix (test tooling) + evidence
area: Ocean OS local timing probe (ocean-protocol tests/local_timing_probe.rs)

Real run on the Studio's Ollama :11434 (`OLLAMA_NUM_PARALLEL=2`, read from
the process env key only), already-loaded qwen4-uncensored:35b-a3b-q4km,
4 at once, ~2k-token prompt, 6 requests, own ssh tunnel closed after, model
left loaded (standing seat). First tokens: 196, 1335, 4483, 6703 ms; the first
two ran together and the next two waited silently for a slot.
The probe's yes/no verdict said "serialized: keep OCEAN_LOCAL_PARALLEL at 1",
which is wrong for a two-slot server, and told the operator to unload a
standing seat's model. It now reports how many ran together (requests whose
first token came before the first finished) and recommends that count, and
the unload line says it is for one-off runs only.
Also: drops a needless borrow clippy flagged in local_contention_processes.rs
(from 264bc953).
Note: load read 17.7 when checked, 23.9 when the run started (lane limit 20);
the run went ahead without a recheck.

Validation: `the_width_of_a_two_slot_server_is_two` (the Studio numbers give
2; the old rule gave "serialized"); the stub test still gets 1 for a serial
server and not-serial for a parallel one. `cargo test -p ocean-protocol` all
pass; clippy clean apart from the known prompt_capture_env.rs:51; docs-check
PASS.
