time:      [05:55] [12-26-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/ocean-week
type:      [feature-request]
area:      [infra]

Three rules came into the root AGENTS.md, and two of them are checked. A new tool has to show that it is used: `docs/new-tools.toml` holds the names of the 109 tools from before and takes a row for each later one, with its first day, the clients that are offered it from the first request on, and the fewest uses a week. `ops/test_new_tools.py` finds the tools in the source code and fails for one that is in neither list. The daily count saves in how many turns each new tool was offered and used, and says after two weeks below the number that its description or place has to change, and after four that it has to go. The count also knows the tools of computers, phones and hands now, which were "another tool" before. The six files in which most changes meet have a limit in `docs/file-size-limits.txt`; `cargo xtask docs-check` fails when one is longer than its number and when a number is higher than on main, which it reads from Git. The job `rules` fetches one more commit for that. The third rule is that a pull request with only tests names the bug that they reproduce.
_________________________________________________________________________________
