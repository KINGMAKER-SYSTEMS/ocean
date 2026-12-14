# Verify a model listing when one capability lookup returns 404

- date: 2026-12-14
- time: 08:16 UTC
- worktree: factory/1051-a-model-whose-api-show-404s-keep-6fa17c
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os (daemon local model discovery)

Once a capability lookup succeeds or has a cached success, a 404 excludes
that model for the current refresh, including a model that shares weights
with a served Ollama tag. The next refresh probes the missing model again.
Endpoints without a capability API still use unfiltered discovery.

## Validation

- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon local_model_discovery` passed all 40 tests.
- `rustfmt --check --edition 2021 --config skip_children=true platform/ocean-os/crates/ocean-daemon/src/local_model_discovery.rs` passed.
- `cargo clippy --locked -j 4 -p ocean-daemon --bin ocean-daemon` passed with no findings in local model discovery.
