time:      [01:55] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/what-was-put-off
type:      [merge]
area:      [frontend]

Merged the helper agents and the fix for closed shared rooms into this branch; both sides changed ten files, none of them in the same place. A page that has learned that Ocean takes message ids now asks again after a post that Ocean could not read, because an older Ocean may have taken its place, for example after an update was taken back. The comment at the close of a shared room and the guide's sentence about approving an agent again follow what the merged branches do. Clippy, all tests of both workspaces and docs-check ran on Linux for the joined state.
_________________________________________________________________________________
