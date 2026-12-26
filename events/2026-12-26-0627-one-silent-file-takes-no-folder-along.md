time:      [06:27] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/turns-wait-for-their-disk
type:      [review]
area:      [backend]

Taking a turn back asked the disk on an async thread before anything else had a limit, so one click on Undo in a chat whose disk was gone stopped the whole daemon. No measurement had reached that line, because none of the chats had a recorded change. The plan now asks through `ocean_spawn::folder`, reads the project on a thread that may be lost, and the route answers 503 with the reason. Carrying a plan out also makes and deletes its waiting folder on a thread that may wait. The other point was the memory of what hangs: `read_in` knew it only by the folder, so one link to a file on a dead disk made the file preview refuse every file beside it, one chat that had written there took the changes away from every other chat in the folder, and one room agent that read behind a link took the shared folder away from all. `read_about` now says what the work is about besides the folder, a named file is asked about before it is read, and the changes of a chat leave out the files whose disk does not answer and say how many. `ask_about_files` replaces the search of the folder rules for silent files, so both ask in the same way. `tests/dead_disk.rs` takes back a chat with a recorded change and asks for a healthy file, the changes of another chat and another file of the room, each after one that hung.
_________________________________________________________________________________
