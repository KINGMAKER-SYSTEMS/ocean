# Local context review fixes

- Time: 15:34 ET, 2026-12-10
- Agent: Codex
- Type: Fix
- Area: Ocean OS local context discovery and transcript retention
- worktree: codex/local-model-context
- Validation: regression tests cover configured Ollama serving limits and model names, retained tool output after a failed metadata probe, and manual compaction with a larger serving window.

Use the backend's configured Ollama serving window before consulting the loaded
runner. Keep local transcript persistence separate from context-driven replay
elision so a temporary probe failure cannot erase stored tool results.
