time:      [23:30] [12-26-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2611-follow-up-for-pr-2516-a-harmless-558df7
type:      [bug-report]
area:      [backend]

A symlink with a harmless name that pointed at a private file answered 403 when the file existed and 404 when it did not, so /v1/fs/file told a caller whether a private file was there. When the path cannot be resolved, the route now follows the link chain (bounded) and answers 403 if the final target is a private name or folder or lies outside the home folder. A plain missing path stays 404. Validation: cargo test -p ocean-daemon --bins filesystem (22 passed).
_________________________________________________________________________________
