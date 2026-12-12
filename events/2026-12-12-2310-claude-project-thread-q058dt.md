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

Session create and session-config `PATCH` now resolve a catalog miss against
the models the configured local, OpenAI-compatible and mesh endpoints serve
(`ocean_providers::discovered_bare_model`). The endpoint the bare id already
routes to in the daemon's environment wins; otherwise the id must be served by
exactly one endpoint. A bare id that several endpoints serve is a 400 that
names the qualified choices. The static catalog still wins, so a hosted id is
never rerouted.

Every session-create rejection now logs a warning and returns its reason in an
additive `error` field on `AgentSessionCreateResponse`. The TUI appends that
reason to the status line it already showed.

Validation: `cargo test -p ocean-providers --lib bare_`,
`cargo test -p ocean-daemon --bin ocean-daemon -- session_create_and_config_accept explicit_session_create session_config_http explicit_project_workspace`,
`cargo test -p ocean-tui a_rejected_request`, and
`cargo check -p ocean-daemon -p ocean-tui -p ocean-acp`.
`native_claude::tests::renewal_preserves_metadata_and_rejects_changed_or_removed_login`
fails in this container on `origin/main` too and is unrelated.

Not done here: no daemon was rebuilt or restarted. A running daemon keeps the
old behavior until a build with this change is installed.
