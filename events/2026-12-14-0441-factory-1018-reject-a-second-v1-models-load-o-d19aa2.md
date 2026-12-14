time: 2026-12-14 04:41 UTC
date: 2026-12-14
agent: ocean-codex
worktree: factory/1018-reject-a-second-v1-models-load-o-d19aa2
type: fix
area: Ocean OS daemon model preloading

Issue #1018: claim a process-wide slot keyed by Ollama root after model
validation and before the running-model snapshot. Concurrent valid loads return
409 naming the in-flight model and requested endpoint. The spawned preload task
owns the slot through completion or failure; distinct roots remain independent.
Local and mesh routes sharing a root share admission. Document the 409 response
and refresh the owning daemon/docs contracts and fixture index.

Validation (from platform/ocean-os):
- `cargo test --locked -p ocean-daemon model_load`: passed, 15 tests. Held
  generation rejects same/different model requests on the same root, then accepts
  a new load after success or failure; another root remains independently usable.
  Mesh coverage pins the peer-named 409 and shared local/peer-root admission.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps -- -D warnings`:
  blocked by 22 existing errors in untouched files (unused/dead Room code and
  Clippy findings in model_picker, room_agent_schedule, room_attachments,
  room_mail_dispatch, room_summary and room_tools); no model_load diagnostics.
- `git diff --check`: passed.
