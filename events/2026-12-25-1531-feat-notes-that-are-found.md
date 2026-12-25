time:      [15:31] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [bug-report]
area:      [backend]

Took the search for notes of an older Ocean out of the start of the daemon. It read the folder of every chat and project before the first answer to `/health`, so one folder on a disk that did not answer kept Ocean from starting, and an unattended update was rolled back. Now the store writes down, when it is first opened, the number of the last note of each project, which needs no other folder. When a chat asks for its notes, Ocean finds the projects that the older rule could have named for that one folder, and the chat uses their notes up to that number. This also finds the notes of a linked worktree in which no chat was saved, and of a new one beside it. The other chats of the repository no longer get them.
_________________________________________________________________________________
