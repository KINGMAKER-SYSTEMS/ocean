time:      [15:33] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/wait-when-nothing-is-free
type:      [bug-report]
area:      [backend]

Two more points of a reader. A chat whose wait ran out while no daemon ran told its hooks nothing: the daemon remembers at the start what waited, and TurnEnd comes as failed. A try for a busy chat that was refused looked for a moment as if it used the chat, and the dispatcher could have slept on although the chat was free; such a try wakes it now.
_________________________________________________________________________________
