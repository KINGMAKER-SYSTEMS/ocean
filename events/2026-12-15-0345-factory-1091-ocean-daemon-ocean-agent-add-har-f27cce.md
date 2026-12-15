time: 2026-12-15 03:45 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
worktree: factory/1091-ocean-daemon-ocean-agent-add-har-f27cce
type: feat
area: Ocean daemon harness profile and agent Minimizer M2c wiring

Completed the Minimizer M2c profile-wiring checkpoint across `ocean-daemon` and
`ocean-agent`:

- Added `HarnessProfile::Factory` (`client_type = "factory"`) and
  `EffectiveHarnessCapabilities::command_output_minimization` in
  `platform/ocean-os/crates/ocean-daemon/src/harness_profile.rs`, enabled by
  default for `Factory`, `Cli`, and `Tui` and off for `Web`, `Voice`, and `Acp`,
  with operator kill-switch `OCEAN_COMMAND_MINIMIZATION=0` (`false`/`off`/`no`/
  `disabled`).
- Threaded `command_output_minimization` through `PromptControl`
  (`with_command_output_minimization`) in
  `platform/ocean-os/crates/ocean-agent/src/lib.rs` into
  `SessionContext::command_output_minimization` while preserving M2 invariants
  (provider-only minimized projections with turn-pinned `read artifact://<id>`
  recovery footers requiring `artifacts == true` and a bound `session_id`; live
  events, checkpoints, and persisted session history remain raw).
- Updated `harness_profile.rs` and `ocean-runtime/src/capability.rs` doc
  comments, `platform/ocean-os/crates/AGENTS.md`,
  `platform/ocean-os/crates/ocean-daemon/AGENTS.md`,
  `platform/ocean-os/crates/ocean-agent/AGENTS.md`, and
  `platform/ocean-os/ROADMAP.md`.

Validation:
- `rustfmt --edition 2021 --check` on all edited Rust files: pass.
- `cargo test --locked -p ocean-daemon harness_profile`: 7 passed, 0 failed
  (including `Factory` profile resolution and `OCEAN_COMMAND_MINIMIZATION`
  kill-switch coverage).
- `cargo test --locked -p ocean-agent --lib prompt_control_`: 3 passed, 0 failed
  (end-to-end propagation into `SessionContext`, provider-only minimized
  projection with `read artifact://<id>` footer, raw live event and persisted
  session history, and `artifact_spill == false` invariant).
- `cargo test --locked -p ocean-agent --lib` (excluding 3 pre-existing unrelated
  failures on base `97b35320`: `every_catalog_model_constructs_a_runtime_wire_model`,
  `every_auth_route_constructs_the_selected_runtime_model`, and
  `claude_code_pre_stream_failover_creates_session_with_route_pin`): 423 passed,
  0 failed, 2 ignored.
- `cargo check --locked --workspace --tests`: pass.
- `cargo xtask docs-check`: pass (32 packages, 182 active Markdown files, 266 local links).
