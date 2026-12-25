time:      [03:50] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/steady-prompt
type:      [review]
area:      [backend]

Corrected what a review of this branch found. The folder, branch and commit are now only in the message that began the turn, and the request trim could drop that message in a long turn that was steered or began with a long text: the newest `[workspace: ...]` line now goes back to the front of such a request, with its room reserved. A context window under 64K tokens keeps listing what a search found, because a few tool results there pushed the definitions out of the request and the tool could no longer be called. The check that a definition is still the current one no longer fails on a number that changes when it is written as text and read again. A model without `call_tool` that copies such a call from an earlier model is told to call the tool by its own name. The terminal no longer shows the workspace line as the text of a picture sent without words. Each correction has a test that fails without it.
_________________________________________________________________________________
