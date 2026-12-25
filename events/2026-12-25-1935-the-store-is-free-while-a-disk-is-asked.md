time:      [19:35] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [bug-report]
area:      [backend]

What the next reader proved with the real daemon, when a disk stops answering while a chat works there. To say that a file named by a note is gone, a search looked for it while it held the store of notes, and every chat uses that one store: one search in such a folder stopped the first step of every other turn. Now the search returns the files, the disk is asked without the store and with the same limit of three seconds as everything else about a chat's folder, and only then the notes are chosen. The same for what the first message is told and for the lessons of a job; a new note asked the disk before the store, but without a limit. When there is no answer, nothing is said to be gone and the note does not remember its files. `POST /v1/memory` looked at its folder on an async thread; now the look has the limit too, and a folder whose disk does not answer is a 503 and not one that nobody finds. Tests let the disk of four chats die in turn and check that the store is free while it is asked.
_________________________________________________________________________________
