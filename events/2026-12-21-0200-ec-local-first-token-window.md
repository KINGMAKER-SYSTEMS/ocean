time: 2026-12-21 02:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

Gated local routes (mesh, ollama, llama-cpp, local openai-compatible) now wait
up to `OCEAN_LOCAL_FIRST_TOKEN_SECS` (default 600s) for the first token instead
of the 120s stall window. A long prefill or a cold weight load made the stall
fire before any token: the request was re-sent (silent server) or the body read
failed with "error decoding response body" (headers sent first). After the
first non-empty delta the stream loop enforces the stall window between events
and ends the turn with "local model sent nothing for Ns after tokens began".
Cloud routes keep the old transport timeouts.

Validation: new `crates/ocean-protocol/tests/local_first_token.rs` (stub, no
model; stall 1s, first-token 5s, prefill 2s). Before: silent prefill re-sent 3
times with no reply; headers-then-prefill and role-chunk-then-prefill failed at
1s. After: all reply with 1 request; a mid-stream stall still ends at ~1s; a
cloud route still fails at the stall window. Red on the previous commit, green
now. `cargo test -p ocean-protocol` all pass; clippy clean on lib and the three
contention tests; docs-check PASS; `cargo check -p ocean-daemon` rc 0.
Context: the offline eval lane's case A4 reported the 120s cap killing slow
local first tokens and listed a separate local first-token cap as a follow-up.
