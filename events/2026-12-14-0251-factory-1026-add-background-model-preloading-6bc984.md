date: 2026-12-14
time: 02:51 UTC
agent: ocean-codex (AgentsWorld run ocean-1026-6bc984, attempt 2, rt-server-2)
worktree: factory/1026-add-background-model-preloading-6bc984
type: feature
area: Ocean OS daemon local Ollama preloading (#1026)

Added authenticated human-menu POST /v1/models/load with configured local-only
resolution, listing/running-state admission and background generation. Preserves
subscriber propagation, parses JSON/NDJSON completion and redacts bounded failure
logs. Added holdable generation fixtures, route manifests/count and local docs.
Validation from platform/ocean-os: cargo test -p ocean-daemon model_load (4 passed);
cargo test -p ocean-daemon --bin ocean-daemon router_contract (9 passed);
cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery (31 passed);
cargo clippy -p ocean-daemon --bin ocean-daemon --no-deps (passed, existing warnings);
cargo fmt --all -- --check and git diff --check (passed).
Full suite intentionally deferred to CI per run instructions; no mesh behavior added.
