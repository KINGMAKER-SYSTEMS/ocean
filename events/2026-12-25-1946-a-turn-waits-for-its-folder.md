time:      [19:46] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [backend]

A turn in a folder whose disk does not answer never came back and took one of the daemon's threads for async work along, so that as many of them as the computer has processors stopped the daemon. It now waits before it reads anything there, on a thread that may wait, looks again every second, and goes on when the disk answers. The terminal and the web app say that the disk does not answer, the voice too after 15 seconds, and Stop ends the turn. The folder picker, the file preview and a new project also asked the disk on such threads; now they do not. Measured with the real daemon beside a mount whose process is stopped: eight requests of each kind at once, and `/health` answers.
_________________________________________________________________________________
