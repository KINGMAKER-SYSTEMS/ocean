time:      [16:10] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/starting-pack
type:      [review]
area:      [backend]

Corrected how the starting code finds what a worktree changed. The correction before this one had asked `git diff-files`, which also names a file whose time is new and whose content is the same. In a checkout that was copied or restored from an archive these are all files, and each was read and parsed again for every chat, so no chat there got code. It is `git ls-files -m` again, which compares the contents, still at the same time as the list of the files. On a Mac a pack in a repository of 50,000 small files took about 0.13 seconds, of which these two questions are 0.1 instead of 0.05 with `diff-files`. In a fresh copy of it a pack takes more than 1 second, because Git reads every file until a command such as `git status` saves the new times; so a copy that large has no starting code until then, and the guide says so. A test gives a file a new time and checks that its stored definitions are used.
_________________________________________________________________________________
