time:      [15:56] [12-24-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/handover-privacy
type:      [bug-report]
area:      [backend]

Four corrections that independent readers asked for after the last groups landed. (1) A handover quotes the user's own requests and lies in `<workspace>/.ocean/handoffs`. The agents of a Room to which that folder was contributed could list and read it with `room_list` and `room_read`. `confine` now refuses the handovers with the code `handover_is_private`, also through a link or in another case, unless the owner contributed the handovers themselves. The rest of `.ocean` stays readable. (2) A daemon that ends without dropping its turns (the watchdog, a second signal, a shutdown over its hard limit) left the shell commands of those turns running, because each command has a Unix session of its own. The next daemon settles such a turn as interrupted, so a second try could run the same command beside the first. All three ways now kill these commands first. What a command has left in the background goes on. (3) A hook's process group is now killed again until it is gone, as shell commands already are, because macOS does not end a group in one step. A hook that runs out of time is itself ended before what it had started. (4) Two test helpers started the real daemon in nearly the same way; one is left.
_________________________________________________________________________________
