time:      [14:39] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/notes-that-are-found
type:      [bug-report]
area:      [backend]

Kept the notes of folders for which an older Ocean took another project. It chose the newest of several projects registered for one folder, and for a linked worktree the project of a folder above before that of the main checkout. The new rule chooses differently there, so `recall` and the first message of a chat no longer found what was saved until then. The first start on a store without places now goes through the folders of all chats and projects, finds each one's project by the old rule and lets its chats keep those notes. It does so once, because later it would hand over newer notes of the other project. All places are written in one transaction, so a start that is cut off does it again.
_________________________________________________________________________________
