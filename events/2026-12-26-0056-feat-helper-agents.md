time:      [00:56] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/helper-agents
type:      [review]
area:      [agent-building]

Corrections after the review of the two helper agents and of the removal of the old helpers. `ops/archive_subagent_runs.py` refused to write the archive as soon as a task or an answer only named the field `decision_token`. It now looks for a field with that name and for the secrets themselves, so such a text is kept as it was. The guide says that an update of Ocean can change `researcher` and `reviewer`, that a room then stops the agent until the owner approves it again, and how to avoid that. The files of the two agents have LF in every checkout, like the other texts that are compiled in, because Ocean knows its own copies by their hashes. Checked with the tests of the script, the new one of which fails on the old script, and with the tests and Clippy of ocean-agent.
_________________________________________________________________________________
