time:      [14:32] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [review]
area:      [backend]

Corrected what a review found in the limit for disk space. On a disk that was completely full, a look could not take the updater's lock, so the build of the updater stayed, and older copies and job output that had been read went for it. Now nothing else is ever deleted for a build that stays, whatever the reason. The build also goes in that same look: without room for the lock no update can take it either, so the daemon deletes the build without it. APFS cannot even rename a folder on a full disk; there the folders inside the build go first, and Cargo's tag last, so that a later look can still finish. The tests that need a full disk use a small ext4 or APFS disk instead of tmpfs, which always has room for a new folder, and run on the Mac of the pull request checks too.
_________________________________________________________________________________
