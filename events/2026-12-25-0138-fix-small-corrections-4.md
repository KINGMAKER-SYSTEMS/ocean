time:      [01:38] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-4
type:      [bug-report]
area:      [backend]

A rehearsal of an update ran `ocean agents lint` in a home folder and got "no agent folders found" with a green exit, although the daemon on the same data listed seven agents. The command looked in ./agents, the daemon in the config folder. Both use the same function now, so the check works from any folder, and when there are no agents it names the folder it looked in.
_________________________________________________________________________________
