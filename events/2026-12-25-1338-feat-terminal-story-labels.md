time:      [13:38] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/terminal-story
type:      [bug-report]
area:      [frontend]

The last reader's two points on the terminal's editor. Saving puts a new file in the place of the old one, and that lost the access list and the tags of the file. On macOS the new file gets them; on Linux a file that has any is written in place. And the new text is written beside the file first in every case, also when it is then written in place, so a full disk shows before the file is emptied.
_________________________________________________________________________________
