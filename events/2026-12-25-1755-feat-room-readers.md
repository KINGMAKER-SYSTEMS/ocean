time:      [17:55] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/room-readers
type:      [review]
area:      [backend]

Corrections after a review of the room readers. The automatic summaries wait for messages only again: they had woken on every hint, and a shared room has a heartbeat, so a failed pass would have asked a model every fifteen minutes in a room where nobody talks. The web app repeats a list request that failed after eight seconds, also while the stream of changes stays open, and applies changes to a page of more rooms that was under way. The Rooms page holds one stream for rooms and not two: a room's event stream brings the changes of the list too when it is asked with list=true, because a browser has six connections for all its tabs. A new name of the owner is announced for every open room with them. The build flag of SQLite is set at the root of the repository, so that it also counts for a build that starts there. A test that could miss its log line does not any more, and comments and the operator guide say what holds now.
_________________________________________________________________________________
