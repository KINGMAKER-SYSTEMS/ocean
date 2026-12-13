# Turn model identity (#854)

- worktree: factory/854-chat-on-a-local-model-says-it-is-2c1749
- date: 2026-12-12
- time: 22:32 UTC
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS turn system prompt

Identify the effective model, provider route, and serving host for each
provider attempt. Ground model self-identification in that system context.

Validation covers the scripted Studio mesh turn through the runtime's normal
prompt dispatch, package formatting, and targeted package lint.
