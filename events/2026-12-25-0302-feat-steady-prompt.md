time:      [03:02] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/steady-prompt
type:      [feature-request]
area:      [backend]

With nine or more tools, a search added its matches to the tool list of the next round, and the next user message forgot them again. The tool list comes first in what a provider caches, so both changes made it bill the conversation anew. The list is now fixed for the chat: `search_tools`, the new `call_tool` and the six essential tools. A search result holds the definitions of its matches, and `call_tool` runs them, in this turn or a later one, for as long as the current definition stands in what the model is sent. Approval, events, live output, hooks and the undo record see the tool that runs; only the saved row keeps the name `call_tool`, and the transcript, tool context, edit record, handoff and advisor view translate it back, so no client needs a rule. Gemini gets `arguments` as text, and the OpenAI Responses body marks `call_tool` as not strict. The two OpenAI routes keep the growing list until a live call there has shown that arguments arrive whole; `CALL_TOOL_ON_OPENAI` switches them. Kimi K3 is unchanged. Checked with Clippy, the tests of the protocol, runtime and agent crates and docs-check.
_________________________________________________________________________________
