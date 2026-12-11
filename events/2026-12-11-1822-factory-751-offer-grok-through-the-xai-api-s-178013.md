# #751 — xAI Grok for tool-enabled agents

- date: 2026-12-11
- time: 18:22 UTC
- agent: codex-rt (codex)
- worktree: factory/751-offer-grok-through-the-xai-api-s-178013
- type: feature
- area: platform/ocean-os provider routing, wire protocol, and daemon model catalog

Add qualified `xai/grok-*` selections to both model picker lists. Chat shares
the speech credential resolver and uses streaming Chat Completions with Ocean's
tool mediation. Existing bare Grok CLI selections retain native dispatch and
the restricted-context guard.

Validation covers auth-file readiness, environment precedence, native context
refusal, and a folder-agent turn that submits the returned API ID, executes
`read`, and returns the tool result to a loopback Chat Completions fixture.
