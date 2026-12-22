```
time:      [15:27] [12-22-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/delete-guard
type:      [feature-request]
area:      [backend]

Follow-up to #2566, which merged without the last commit of its branch. The rules now also cover, on macOS, the keychain folder (locked) and Application Support (treated like ~/.config), and the root folder of a mounted disk; find follows the same rule against emptying a main folder as rm, and needs a filter that picks out files, where an age counts after ! too; a guard that sudo runs as root creates no files. The guard also disturbs scripts less: commands get a path that stays the same when the daemon restarts, so a build folder that saved it keeps working; a link to a guard program behaves like the program; a wrapper that runs the next rm on the search path no longer goes back and forth with the guard; rsync options without a value are no longer taken for ones that may have one; and a refusal reaches the bash result when the command cleaned its environment. Scheduled package updates try a revision again a day after its guard failed. docs/OPERATIONS.md, "Delete guard", has the rules and the effects on scripts. Validation on macOS with /bin/bash and Homebrew bash and a temporary HOME: the whole ocean-daemon package (1592 passed in the binary, 34 in delete_guard, which also passed in 3 more runs), ocean-agent, ocean-runtime, ocean-protocol and ocean-providers (1926 passed), ops/test_ocean_update.py (24 passed), ops/test_update_ocean_daemon.py (38 passed), cargo fmt --check, clippy for the three crates, and cargo xtask docs-check. On Linux, in an Ubuntu 24.04 container: delete_guard (34 passed with 4, 2 and 1 CPUs) and the runtime tools tests (304 passed).
_________________________________________________________________________________
```
