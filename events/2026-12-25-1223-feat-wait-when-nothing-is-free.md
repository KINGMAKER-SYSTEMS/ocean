time:      [12:23] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [review]
area:      [backend]

Corrections after a review of this branch. A chat that has waited for hours no longer fails because its provider is out of reach at that very moment: its first round is repeated as patiently as a later one, and after that the chat waits again. A message that came with a deadline keeps it while it waits. A wait that a person stops at once is over for the clients too, and one that is just beginning its turn can no longer be changed. In the web app a stream that comes back does not send queued messages past a chat that waits. The web app and the editor save a chosen model for a chat only when that chat needs it, just before the next message, and the web app offers to let a local chat leave when a message was refused. "Default model" undoes a saved model. A login hub serves all rounds of a borrowed turn from one login. `ocean-providers` compiles by itself again, and the lock file of the desktop app is up to date. Validation is in the pull request.
_________________________________________________________________________________
