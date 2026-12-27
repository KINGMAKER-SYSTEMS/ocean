time:      [03:28] [12-27-26]
agent:     [claude] [opus 5.6]
worktree:  fix/release-main-fetch
type:      [gh-actions]
area:      [infra]

The macOS release job checked that a tag is on main by fetching main once more, without a login. That works only while the repository can be read without one, so the job failed for v0.2.26. The checkout before it already fetches every branch with full history, so the second fetch is gone and the check reads the branch from there. The check itself is the same: a tag that is not on main still fails. The publish job read the tag ruleset without a login too, and now reads it with the job's own token. The Linux build jobs ran out of disk on the smaller machines of a private repository, which failed every pull request, so they first remove large tools that nothing here uses.
_________________________________________________________________________________
