time:      [09:35] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/hook-events
type:      [review]
area:      [backend]

Corrected what the readers of the hooks found. The web app shows the line about a hook that stopped something or failed, where it happened in the reply. A hook whose JSON is cut off or has text beside it now fails instead of passing, so with on_failure = "block" the action does not happen. After SessionEnd, SessionStart waits for the first turn that is opened, so a message that a hook stopped or that found no model ready no longer uses it up. A slow hook, or one that says something else each time, no longer hides from the repeat guard that a model repeats itself. ocean hooks test knows Ocean's own names of the tools. The log of a call no longer gets the text of a failed turn, which can quote a hook. A PreCompact hook that fails is named below the summary, and its time is not taken from the model's. Checked with the tests and Clippy of ocean-hooks, ocean-agent-sdk, ocean-runtime, ocean-agent, ocean-cli, ocean-tui, ocean-core and ocean-daemon, the tests of ocean-surface-ui, and docs-check.
_________________________________________________________________________________
