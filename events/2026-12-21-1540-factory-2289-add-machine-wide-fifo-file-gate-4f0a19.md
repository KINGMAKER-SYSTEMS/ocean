# Machine-wide FIFO file gate for local model requests

- worktree: factory/2289-add-machine-wide-fifo-file-gate-4f0a19
- date: 2026-12-21
- time: 15:40 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: platform/ocean-os/crates/ocean-protocol providers/openai.rs, docs/OPERATIONS.md (#2289, part of #2263)
- validation: `cargo test -p ocean-protocol` gate unit tests and `local_contention`, `local_contention_processes`; `cargo fmt -p ocean-protocol --check`.

Local providers (Ollama, llama.cpp, loopback openai-compatible) now wait in one first-come-first-served line per model across every Ocean process on the host, through ticket and slot lock files in `OCEAN_LOCAL_GATE_DIR`; `OCEAN_LOCAL_PARALLEL` raises the per-model count. Cloud providers and mesh peers are unchanged. Server alias/cap, wait limit, status line and the orphan sweep are left to later tasks.
