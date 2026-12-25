time:      [15:25] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/room-readers
type:      [feature-request]
area:      [backend]

Reads of the room database no longer wait for each other or for a change: beside the one writer, Rooms lends up to sixteen readers with a connection each, every read is one transaction, and both calls let the other tasks of their thread go on. The three daemon-wide wake channels are gone. RoomWakes gives each watched room a channel of its own, and an open view is one task that reads only after a hint of its own room. GET /v1/rooms/changes sends the row of each room that changes, at most once a second per room, so the web app loads its room list once instead of every eight seconds. /metrics shows how long calls waited and ran, a slow one names the code that made it, and room maintenance empties the write-ahead log. Measuring showed that searches side by side were slower than one after the other: the SQLite that rusqlite builds keeps one lock around the page caches of all connections, so .cargo/config.toml builds it without that. On a file of 200,000 messages, with four searches running all the time, a post now takes a tenth of a millisecond and at worst 10; before it took 113 and at worst 2,900. No table and no answer of an older route changed. One thing about open views is now on purpose: after a room is closed the stream stays open and quiet, as it did in practice, because a client that loses it only asks for a room that is gone.
_________________________________________________________________________________
