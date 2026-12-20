time: 2026-12-20 23:50 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

Local `ollama` and `llama-cpp` turns now wait at the same per-model gate that
mesh peers use. Before this, several turns sharing a one-slot local server each
sent a request; the queued ones received nothing, tripped the stall timeout and
were re-sent, while the server still ran the abandoned copies. New
`OCEAN_LOCAL_PARALLEL` (base URL or `*`, default 1) lets a multi-slot server
take more. Documented in `platform/ocean-os/docs/OPERATIONS.md`.

Validation: new `crates/ocean-protocol/tests/local_contention.rs` (neutral
stub, no model, stall window scaled to 1s). Before: 5 concurrent ollama turns
replied 1-2/5 with 11-13 requests sent; 3 turns sent 5 requests and the slowest
took 3.36s. After: 5/5 and 3/3 replies, one request per turn, slowest 3-turn
reply 2.02s. The test fails on the old code (red-proof) and passes on the new.
`cargo test -p ocean-protocol`: all pass. Clippy clean on the lib and new test;
`tests/prompt_capture_env.rs` has a pre-existing clippy warning, untouched.
Limits: the gate is per daemon process; several daemons sharing one server
still queue there. Not run against a real local model.
