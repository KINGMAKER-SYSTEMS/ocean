time: [01:42 UTC] [2026-12-14]
agent: [ocean-codex] [factory run ocean-1002-808889, attempt 1]
worktree: [factory/1002-model-picker-entries-carry-local-808889]
type: [fix]
area: [ocean-daemon] [ocean-providers]

Issue #1002. Share the provider/model-keyed local-state projection across
`models`, `routes`, and grouped `picker` entries. Add `LocalModelState.endpoint`;
the catalog assigns `local` to non-mesh local routes and the peer suffix to mesh
routes. Hosted entries still omit `local`; unknown serving fields remain null.
Discovery remains advisory and does not load or unload models.

The catalog regression covers a loaded Ollama model's size, context, expiry,
and endpoint, two mesh peers with different load states, unknown llama.cpp and
OpenAI-compatible state, and omission of local metadata from hosted entries.
The mesh HTTP fixture checks that picker and route local blocks match.

Validation from `platform/ocean-os`, using this run's scratch Cargo home,
target and temporary directories and `RUSTC_WRAPPER=` (the inherited sccache
wrapper rejects the long scratch Unix socket path):

- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon model_catalog::tests`
  passed: 5 tests.
- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon tests::model_catalog_`
  passed: 9 tests with a scratch HOME/config/auth path and empty
  `OCEAN_MESH_PEERS`, `OCEAN_OLLAMA_BASE_URL`, `OCEAN_OLLAMA_MODELS`, and
  `OCEAN_LOCAL_CONTEXT_WINDOWS`. The first run inherited the machine's mesh
  configuration and failed the existing static-list comparison; the isolated
  rerun passed without changing that test.
- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon local_model_discovery::tests`
  passed: 25 tests.
- `cargo test --locked -j 4 -p ocean-providers` passed: 144 unit tests and
  6 integration tests.
- `cargo clippy --locked -j 4 -p ocean-daemon -p ocean-providers --all-targets --no-deps`
  passed with existing warnings in unchanged code.
- `cargo fmt --all -- --check` passed.
- `git diff --check` passed. The change adds no dependencies, credentials,
  private components, or deployment changes; the full daemon suite is left to CI.
