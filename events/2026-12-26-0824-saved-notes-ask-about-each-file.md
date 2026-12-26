time:      [08:24] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [backend]

Two corrections after the last review. A saved note can name a file that a link in the working copy leads to on another disk. When that disk did not answer, the whole working copy counted as silent, so chats beside it lost their diff, their handover and the project's commands. Notes and lessons now ask about each such file by itself. And who gives a disk ten seconds, such as a handover, is no longer refused because somebody with three seconds has just given up on the same folder. The test beside a stopped mount has a chat that gets such a note, and what must still work there.
_________________________________________________________________________________
