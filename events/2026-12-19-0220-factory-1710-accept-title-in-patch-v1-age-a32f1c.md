# Accept title in PATCH /v1/agent/sessions/{id}/config (#1710)

- worktree: factory/1710-accept-title-in-patch-v1-agent-s-a32f1c
- date: 2026-12-19
- time: 02:20 UTC
- agent: ocean-glm (Ocean glm/glm-5.3-flash) on maj (factory run ocean-1710-a32f1c, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo fmt -- --check crates/ocean-daemon/src/main.rs crates/ocean-agent/src/lib.rs` passed; `cargo test --locked -p ocean-daemon --bin ocean-daemon session_config` passed (8 passed, 0 failed, including the new `session_config_http_patch_persists_user_title_and_source`); `cargo clippy --locked -p ocean-agent --lib` and `cargo clippy --locked -p ocean-daemon --bin ocean-daemon` exited clean; `cargo test --locked -p ocean-agent --lib session_model` passed (2 passed, 0 failed).

`PATCH /v1/agent/sessions/{id}/config` now accepts an optional `title` string
alongside the required `model` (`AgentSessionConfigPatchRequest`), keeping
`deny_unknown_fields` so any key other than model/title is still a sanitized
`400 invalid_request`. A title write trims, refuses an empty/blank title with
`400 "title must not be empty"` before any mutation, and persists through the
new `AgentRuntime::set_session_title_with_lease` (load-mutate-save under the
same per-session lease as the model pin) via `Session::set_user_title`, which
sets `title_source` to `user` so it survives restart and automatic titling
never replaces it. `session_config_json` (GET and PATCH projection) now
reports `title` and `title_source` from the persisted session via two added
`SessionModelConfig` fields populated in `from_session`. Covered by the new
daemon test asserting: user title persisted with source `user` over a
pre-existing auto title, empty title refused without mutation, model-only
PATCH leaves the title unchanged, title-only change with the same model
renames, and the extra-key rule still rejects `skills`.
