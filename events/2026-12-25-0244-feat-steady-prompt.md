time:      [02:44] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/steady-prompt
type:      [bug-report]
area:      [backend]

Results of project MCP servers, plugins, extra tools and Room tools reach the agent loop without the wrapper that spills a long output to the artifact store. The loop kept their first 32 KiB and told the model that the rest was shown in the UI, which the model cannot open, so the rest was lost to it. The loop now has the session's store in `AgentConfig::artifacts` and saves the whole text there before it cuts; the marker names `artifact://<id>` and the byte offset to read on from. The agent sets the store only when the turn still offers `read` and its artifacts are on. The marker stays as it was without a store, when the text is over the store's quota, and when the producer had shown only a part. Files that such a tool returns beside its content are kept in the same way; before, they were always reported as not kept. `CapabilityRegistry::artifacts_for` is now the one place that finds a session's store. Checked with Clippy, the tests of the runtime and agent crates and docs-check.
_________________________________________________________________________________
