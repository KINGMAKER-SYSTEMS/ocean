# Tag headless and factory sessions with client_type at creation (#1714)

- worktree: factory/1714-tag-headless-and-factory-session-dcb7d3
- date: 2026-12-19
- time: 00:50 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1714-dcb7d3, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-agent, platform/ocean-os/crates/ocean-daemon
- validation: `cargo fmt --check -p ocean-agent -p ocean-daemon` (exit 0), `cargo clippy --locked -p ocean-agent --lib -- -D warnings` (exit 0), `cargo clippy --locked -p ocean-daemon --bin ocean-daemon -- -D warnings` (exit 0), focused `ocean-agent` tests (`create_session_mints_empty_workspace_bound_session_without_a_prompt`, `headless_client_type_keeps_surface_flag_and_prompt_identical_to_none`, `surface_flag_taxonomy_is_canonical`, `legacy_session_without_client_type_loads_as_none`: 4/4 passed), focused `ocean-daemon` tests (`harness_profile` 8/8 passed; `agent_turn_without_client_type_persists_headless_and_preserves_factory_and_legacy` 1/1 passed; `session_` 58/59 under worktree `TMPDIR` and `project_get_preserves_workspace_session_association_and_response_contracts` passed under `TMPDIR=/tmp`).

Newly created sessions that omit `client_type` (or supply a blank string) now persist `client_type = "headless"` across `AgentRuntime::create_session_with_model`, `record_new_provenanced_turn_started_with_lease`, direct `run_prompt`/`run_fake_prompt` session creation, and the daemon turn intake paths (`POST /v1/agent/turns`, `POST /v1/prompt`, `POST /v1/requests`). Explicit `"factory"` turns persist `"factory"` and continue mapping to `HarnessProfile::Factory`. Both `"headless"` and `"factory"` stay out of `system_prompt::surface_flag`; `"headless"` maps to the default `HarnessProfile::Cli` fallback and leaves system prompts identical to `None`. Resuming an existing legacy session without `client_type` does not rewrite its stored `client_type`.
