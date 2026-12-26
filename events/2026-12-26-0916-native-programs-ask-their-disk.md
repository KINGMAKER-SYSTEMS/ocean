time:      [09:16] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [backend]

Two points of the last review, both from this branch meeting the native runs on main. A turn now waits for its disk before its hooks run, so one that was stopped during that wait kept its message only as a notice, and no model ever got it. The message is marked before the wait when no hook has to look at it. And Grok, Cursor and Antigravity were still started straight on an async thread, in a folder whose disk may have gone silent since the turn began. They now start through ocean_spawn::folder like every other program, and the turn asks its disk again after the permission question.
_________________________________________________________________________________
