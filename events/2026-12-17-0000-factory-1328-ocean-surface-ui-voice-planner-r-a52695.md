# ocean-surface-ui voice/planner.rs validate_required and escape_markdown_text unit tests (#1328)

- worktree: factory/1328-ocean-surface-ui-voice-planner-r-a52695
- date: 2026-12-17
- time: 00:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5, AgentsWorld factory run ocean-1328-a52695)
- type: tests
- area: apps/ocean-surface/crates/ocean-surface-ui/src/voice/planner.rs

Added direct unit tests for validate_required (char-counted limit, blank and overlong errors) and escape_markdown_text (`)` list delimiter, headings, each structural punctuation, CR dropped, leading whitespace escaped per line only, plain text unchanged). No production code changed.

Validation: `cd apps/ocean-surface && cargo test -p ocean-surface-ui voice::planner::`; rustfmt --check on the changed file.
