# Let spoken turns use their own model

- worktree: voice-model-choice-1222
- date: 2026-12-22
- time: 13:20 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-daemon spoken turns and call answers
- validation: `cargo test --locked -p ocean-daemon voice_role`; `cargo test --locked -p ocean-daemon model_roles`; `cargo test --locked -p ocean-daemon call_runner_`.

`[roles] voice` in `ocean.toml` now names the model for spoken turns and call answers. A model chosen in the request, by a named agent or for the session still wins, and `POST /v1/agent/voice` accepts an optional `model_id`. With no `voice` entry nothing changes. Calls still get no tools.
