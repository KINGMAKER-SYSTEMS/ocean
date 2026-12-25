time:      [03:24] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/saved-queue
type:      [review]
area:      [backend]

Corrections after a review of the message queue, and the merge of main with the list of running turns. A queued project command that a restart cut off began again from its template, because the saved command replaced the notice that Ocean had restarted. The resumed turn no longer carries it. The test of a removed device now covers a turn that works on a message: that message and what is beneath it stop, and what else the chat waits for stays. The merge brought callers that wait for a session only for a moment. Such a caller could be handed the session just as it gave up, and then nobody told the dispatcher that the session was free, so a queued message could wait until something else happened. Giving up tells it now. The documents say what a restore starts again, what removing a device does to messages that are queued or waiting, and what level 4 of session_messages means.
_________________________________________________________________________________
