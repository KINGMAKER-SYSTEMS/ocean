# Local model context budgets

- Time: 15:22 ET, 2026-12-10
- Agent: Codex
- Type: Fix
- Area: Ocean OS local provider routes and session context
- worktree: codex/local-model-context
- Validation: exact-route override, loaded Ollama matching, and model-specific llama.cpp HTTP regression tests.

Each resumed turn and manual compaction uses the serving context reported by the selected native local backend when available. Operators can configure exact route budgets for compatible servers or installations whose context metadata is missing.
