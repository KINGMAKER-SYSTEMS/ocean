time: 2026-12-13 13:58 UTC
agent: codex-rt (codex)
worktree: factory/886-apply-remembered-refusals-to-mod-295d29
type: fix
area: provider and daemon account readiness

Project remembered refusals after catalog discovery and filter hosted fallback targets while allowing explicit recovery.
Validation: 33 provider tests, 39 daemon catalog/picker/discovery tests, the real-turn observer test, and Clippy consumer checks passed. Formatting differences are confined to the existing local fallback code and fixture.
