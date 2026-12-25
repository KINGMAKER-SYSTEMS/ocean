time:      [15:09] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [bug-report]
area:      [backend]

Eight points of the reader who checked how the chats that wait fit with the lanes before them. The dispatcher took a turn slot before it looked whether the chat was free, and gave it back; with a second message waiting for a slot that woke it again at once, without end. It looks at the chat first now. A chat waited for a model that nobody had signed in for when its first stand-in was down: the refusal of a stand-in no longer speaks for the model that was asked for. Programs got no time at which a limit ends when that model was only down. The background commands of a chat were killed when its wait ran out, but not when it was cancelled. After a long wait the next message told the hooks that the chat starts again, and a wait that was cancelled or ran out told them nothing; TurnEnd says so now. A reopened chat with queued messages still said that its turn had failed. Three documents said that /stop kills the commands of a chat that waits.
_________________________________________________________________________________
