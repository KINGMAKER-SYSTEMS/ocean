time:      [14:23] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/room-readers
type:      [refactor]
area:      [backend]

Reads and writes of the room database have different names now, and the compiler keeps them apart. In ocean-store, RoomReader has every read and RoomWriter every change; the writer lends its reader. In the daemon, Rooms takes the place of the shared handle and its two helper functions: read lends the RoomReader and write the RoomWriter, both on the same lock as before. All places are sorted. Three things that looked like reads were not: the lookup of a message already sent from here mints the id of this Ocean on first use, and the two steps of the attachment clean-up that delete files must keep others from adding a row meanwhile. They are writes. Nothing changes for a user; it is the ground for reads that do not wait for each other.
_________________________________________________________________________________
