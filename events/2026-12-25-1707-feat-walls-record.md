time:      [17:07] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/walls-record
type:      [review]
area:      [backend]

Corrections after the review of the walls. `ocean doctor walls` said that nothing would have been blocked even where nothing had ever been recorded, and an outage of the log left no trace. The record now holds when recording first worked, when it last did and for how long in all, and that time counts only while the stream is known to run; the command shows it and gives no verdict while there is a problem. The recorder stops after the turns have drained, and a record that cannot be read is left alone instead of being replaced by an empty one. On Linux a project with a private folder in it could start no command behind a blocking wall: a folder is now always mounted before what is in it, so the innermost place decides, on macOS too, and a private place behind a link no longer breaks the wall. The guide says which private files stay readable.
_________________________________________________________________________________
