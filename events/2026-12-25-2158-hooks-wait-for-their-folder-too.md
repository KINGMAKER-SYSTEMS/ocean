time:      [21:58] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [backend]

A turn already waited for a folder on a disk that does not answer, but its hooks did not: they looked there and started their programs on async threads, `UserPromptSubmit` before the wait and `TurnEnd` after a waiting turn was stopped, and each cost the daemon a thread. Now `ocean_spawn::folder` asks the disk, on a thread that may be lost, once for everybody who wants to know. A turn waits before its first hook. A hook that finds no answer for ten seconds runs without its folder and always keeps its own time limit. A disk that only has to wake up is no longer reported: clients hear of the wait after ten seconds instead of three, the turn becomes silent for the `Notification` hooks and in `GET /v1/running` like any other, which then names the disk, and the line in the terminal and the web app goes away as soon as the disk answers. The question also had to change: Linux answers the attributes of a folder on NFS, and since version 4 even its list, from memory while the server is gone, but not how full the disk is. Measured with the real daemon beside a stopped mount and beside an NFS server behind a firewall, eight turns at once, with hooks: `/health` answers all the time, every stopped turn is told, and the others go on when the disk is back.
_________________________________________________________________________________
