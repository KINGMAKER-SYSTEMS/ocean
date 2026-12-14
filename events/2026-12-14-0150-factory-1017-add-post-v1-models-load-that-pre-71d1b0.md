# Issue #1017 — background Ollama preload

- worktree: `factory/1017-add-post-v1-models-load-that-pre-71d1b0`
- date: 2026-12-14
- time: 01:50 UTC
- agent: ocean-codex
- type: code
- area: `platform/ocean-os/crates/ocean-daemon`, runtime documentation
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load` (7 passed); `cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery` (25 passed); `cargo test --locked -p ocean-daemon --bin ocean-daemon router_contract -- --test-threads=1` (9 passed); `cargo fmt --all -- --check` (passed); `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps` (passed with existing warnings, none in the preload module); `git diff --check` (passed)

Added the human-menu-only `POST /v1/models/load` next to model selection with
its existing HTTP guards. Configured Ollama and native-Ollama mesh routes are
validated against live endpoint listings before the runner snapshot is returned
with 202. Prompt-free generation runs in the background with a ten-minute
timeout, source bearer support, and completion/error logging. No model selection
or agent-tool authority changes. The stub records, holds, fails and completes
preloads; focused tests cover request shape, runner state, mesh routing, refusal
statuses and asynchronous failure logs. Router discovery/count contracts and
the architecture/operator references now include the endpoint.
