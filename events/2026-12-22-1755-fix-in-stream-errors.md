```
time:      [17:55] [12-22-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/in-stream-errors
type:      [bug-report]
area:      [backend]

A rate limit, overload or spent quota that a provider sends after HTTP 200 now gets the same type as one sent before the stream, on every SSE route and not only on Claude. The new failure::in_stream_error in ocean-protocol builds a ProviderError with the status of the same refusal and its JSON body, so the failure table reads both alike, and a turn that has shown nothing yet can be repeated or fail over instead of ending. Chat completions also reads an error sent as a plain string. A Codex response.failed counts as a server error unless its code refuses the request itself. Gemini reads error frames and blocked prompts: a blocked prompt ends the turn with its reason and is sent once, where it used to look like a dropped stream and was sent again. Refused content stays final everywhere, and Claude keeps its statuses and retries. The provider's text stays out of retry events. Validation on macOS with a temporary HOME: the new tests failed before the change; ocean-protocol (446 passed), ocean-runtime (662 passed) and ocean-agent (601 passed) pass with it, and 15 more runs of sse_errors and round_retry passed; cargo fmt --check, clippy for ocean-protocol and ocean-runtime, and cargo xtask docs-check are clean. No provider was called.
_________________________________________________________________________________
```
