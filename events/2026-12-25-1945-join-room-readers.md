time:      [19:45] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/room-readers
type:      [merge]
area:      [backend]

Joined the readers of the room database with the lanes before them. The mark that keeps a room on its owner's own computers is read with `RoomReader` and changed with `RoomWriter`, like everything else about a room, and the three places that ask for it use `Rooms::read`. The daemon has 216 routes, 65 of them for rooms. The entry of the summaries in the daemon's AGENTS.md names the subscription that they follow, `messages()`.
_________________________________________________________________________________
