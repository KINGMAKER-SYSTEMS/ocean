time: 2026-12-13 19:20 UTC
agent: codex-rt (codex)
worktree: factory/952-let-an-agent-package-limit-or-fo-fd2229
type: feature
area: Ocean agent package model fallback

Added the optional agent.toml fallback policy to named and persistent Room turns. The policy filters selection-time, pre-stream, and local or mesh alternatives and reports terminal model availability errors when it prevents a reroute.

Validation: 15 focused Agent tests, 12 Providers fallback tests, 3 daemon admission tests, and the locked daemon build passed. The full locked Agent suite had 409 passes and six failures reproduced on origin/main at be794014.
