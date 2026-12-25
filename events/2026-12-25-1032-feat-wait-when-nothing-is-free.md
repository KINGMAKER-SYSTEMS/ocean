time:      [10:32] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [feature-request]
area:      [backend]

A chat that starts on a local model now stays on its owner's own computers, and the client says so in one sentence. The mark `local_only` is saved with the chat and goes with every request of it, and the one exit for all model requests refuses one that would leave: a turn, a stand-in, a title, a summary, a council, the advisor or work given to another chat. Only a person who chooses a hosted model for the chat takes the mark away, and is told that too. An agent (`local_only` in its `agent.toml`) and a room (in its preferences) can have the mark as well. A local model that its server loaded again with less room gets a history that fits, in the middle of a turn. Titles and the advisor's severity come as JSON of a given shape and are no longer guessed from words. A model download that stalls is asked for again, can be cancelled, and waits behind another one. Waiting in line for a local model ends after five minutes. Validation is in the pull request.
_________________________________________________________________________________
