# Session create accepts the bare id of a local model

- worktree: claude/project-thread-q058dt
- date: 2026-12-12
- time: 23:10 UTC
- agent: Claude (claude-fable-5-2)
- type: fix
- area: Ocean OS daemon session model pin, providers, TUI

A chat on a local model failed on every message with
`HTTP status client error (400 Bad Request)` for `POST /v1/agent/sessions`.
The surface held the model's bare wire id (`qwen4-uncensored:long-context`).
`GET /v1/models` lists a discovered local model with that bare `id`, but
session create resolved the request through the static catalog only, which
knows a local model by its qualified route (`openai-compatible/<name>`,
`mesh/<name>@<peer>`). The refusal logged nothing and had no body.

Session create and session-config `PATCH` now resolve a catalog miss as a bare
id (`ocean_providers::discovered_bare_model`). A bare id is pinned only as the
local route the daemon's resolver already gives it, which is where a turn
carrying the same bare `model_id` runs. Discovery can veto that route when its
endpoint answered and does not serve the model. A missing listing cannot. A
bare id that routes elsewhere or nowhere while a configured endpoint serves it
is a 400 that names that endpoint's qualified ids. The static catalog still
wins, so a hosted id is never rerouted. A mesh model's listed bare id
(`<name>@<peer>`) is accepted too.

Every session-create rejection now logs a warning and returns its reason in an
additive `error` field on `AgentSessionCreateResponse`. The TUI shows that
reason as written in place of the status line, and treats a bare local id and
the qualified local route the daemon pins it as as one selection, so a typed
`/model <name>` reports "model pinned".

An independent review of the first version found that it could pin a bare id
on an endpoint a turn with that id would not use. This version removes that.

Validation: `cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp`,
`cargo test --locked -p ocean-tui`,
`cargo test --locked -p ocean-providers --lib a_bare_id`, and
`cargo test --locked -p ocean-daemon --bin ocean-daemon -- session_create_and_config_accept explicit_session_create session_config_http explicit_project_workspace model_catalog`.
`native_claude::tests::renewal_preserves_metadata_and_rejects_changed_or_removed_login`
fails in this container on `origin/main` too and is unrelated.

Not done here: no daemon was rebuilt or restarted. A running daemon keeps the
old behavior until a build with this change is installed.
