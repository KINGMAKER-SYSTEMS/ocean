```
time:      [20:14] [12-22-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/deepseek-reasoning-replay
type:      [bug-report]
area:      [backend]

Ocean now sends DeepSeek's stored reasoning back with every request. DeepSeek's thinking-mode guide says that a request with tools must pass back the reasoning_content of all earlier turns; Ocean dropped it at the start of each turn and again in the request builder. convert_messages in ocean-protocol now writes it for assistant rows whose provider is deepseek, whatever their model, and leaves the field out for a row without stored reasoning. Reasoning from another provider is never sent to DeepSeek, and DeepSeek's goes to nobody else; Kimi K3 and GLM are unchanged. ocean-agent no longer strips DeepSeek reasoning from the history of a turn. Manual compaction still does: that request has no tools, DeepSeek ignores the field there, and counting it could make a compaction refuse a chat that fits. Follow-up requests grow by the earlier reasoning. Validation on macOS with an empty temporary HOME: the two new request tests and the changed history test failed before the change, and the new compaction test fails when compaction keeps the reasoning; ocean-protocol (449 passed), ocean-agent (602 passed) and the ocean-daemon binary (1622 passed) pass with it; cargo fmt --check and cargo xtask docs-check are clean, and so is clippy for ocean-protocol and for ocean-agent without its tests. No provider was called, so the effect on DeepSeek's cache counts is not measured here.
_________________________________________________________________________________
```
