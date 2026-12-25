time:      [15:15] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [bug-report]
area:      [backend]

The last two points of the review. On a full APFS disk nothing can be renamed, so no old copy could go, and the limit for disk space did nothing on a Mac without the updater's build. A copy is deleted where it is then, its list first, so that nobody restores half of one. While the build of the updater goes on a full disk, the updater's lock is taken as soon as there is room for it: before, an update could begin while its files were still being deleted.
_________________________________________________________________________________
