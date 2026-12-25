time:      [13:45] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [review]
area:      [backend]

Corrected two mistakes that a review found in the limit for disk space. When a look at the disk met a running update, the updater's build stayed and copies, undo data and job output went for it. The build of the updater is now a kind of its own, apart from its source, and nothing else is deleted for it: `storage-limit` stays until a later look deletes it. The undo record also counted the indexes that Git keeps beside its packs as space that packing frees, so with many small files a look packed again and again and stayed above the limit. It now counts only packs and loose objects. Two new tests fail without these changes: one with the updater's lock in place, and one with a packed record of ten thousand small files. `ocean doctor` also names the folder of the programs again, not that of the delete guard. The operations guide says what to do when a power failure left the updater's lock behind.
_________________________________________________________________________________
