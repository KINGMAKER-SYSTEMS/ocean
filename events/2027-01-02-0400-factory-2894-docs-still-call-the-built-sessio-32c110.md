---
time:      [04:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2894-docs-still-call-the-built-sessio-32c110
type:      [docs]
area:      [platform/ocean-os] session tools and notes are built in crew manifest, agent examples, ARCHITECTURE
---

The crew manifest (two lines), `docs/examples/agents/README.md` and the messages row of `ARCHITECTURE.md` now say the session tools and notes are built and link to `SESSION_MESSAGES.md`; the examples README says tasks go only to top-level folder agents. `SESSION_MESSAGES.md` and `folder-as-agent.md` are unchanged.

Validation: grep for "planned" beside SESSION_MESSAGES links in the two files finds nothing.
