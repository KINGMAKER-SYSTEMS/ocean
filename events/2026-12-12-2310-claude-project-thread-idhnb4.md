# One model picker for every client

- worktree: claude/project-thread-idhnb4
- date: 2026-12-12
- time: 23:10 UTC
- agent: claude (claude-opus-5-5)
- type: fix
- area: Ocean OS model catalog, TUI and Surface model pickers, Gemini effort

`GET /v1/models` gains an additive `picker`: only models that can run on this
daemon (ready, and for local endpoints actually served), newest version per
model line, one entry each, grouped by provider with Local first. Operators
keep or hide routes with `OCEAN_PICKER_SHOW` / `OCEAN_PICKER_HIDE`. The TUI
`/models` picker and the Surface composer render it with group headings and
fall back to `routes` on older daemons.

Gemini: Antigravity's one-id-per-effort listing collapses to one entry per
model with real effort levels (the native CLI picks the matching `agy` id per
turn), and Gemini 3+/4 API routes offer low/medium/high, sent as
`thinkingConfig.thinkingLevel` instead of a token budget.

Validation: `model_picker`, `antigravity`, `model_catalog_`, `models_`,
`effort`, `xai_`, `session_config_` daemon filters; `ocean-protocol` and
`ocean-providers` suites (one pre-existing native_claude renewal failure on
main, unrelated); full `ocean-tui` binary tests; `ocean-surface-ui`
model_control tests and wasm32 check.
