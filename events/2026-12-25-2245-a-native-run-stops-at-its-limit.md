time:      [22:45] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/native-runs-in-the-open
type:      [feature-request]
area:      [backend]

A request that said `max_turns` 80 got as many steps as it liked on Grok, Cursor and Antigravity, because Ocean counted a whole run of such a program as one round. Now each tool that the program starts and its answer count as a step. At the limit of the request Ocean stops the program with everything that it started, keeps the text and the steps, and ends the turn with `max_turns`; `model_rounds` tells how many steps it took, so that a follow-up gets what is left. Grok also gets the number itself, if its help names the option, and its own ending at a limit reads the same. Only a request that sets a limit has one, and never a person's own chat, whatever its client sends; there the status line of the terminal says how many steps it took so far. A program that ends well after an answer but without its closing event now counts as finished, and the chat says so, as it does for an answer that was cut off. Checked with Clippy and the tests of ocean-protocol, ocean-runtime, ocean-agent, ocean-tui, ocean-daemon and ocean-cli.
_________________________________________________________________________________
