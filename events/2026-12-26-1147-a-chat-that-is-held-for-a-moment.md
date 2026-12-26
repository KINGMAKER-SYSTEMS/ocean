time:      [11:47] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/ocean-week
type:      [bug-report]
area:      [testing]

The test a_helper_that_stays_tells_nothing_to_a_chat_that_does_not failed once on a busy Mac: it changed the model of the chat right after its turn had saved its end, while that turn still held the chat, and the daemon answered that it should try again shortly. The test does that now. And the weekly count took a program's message that no model got for one that the owner had typed, because such a message is kept without the flag of its client.
_________________________________________________________________________________
