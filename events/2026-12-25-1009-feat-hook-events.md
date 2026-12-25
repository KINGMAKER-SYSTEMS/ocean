time:      [10:09] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/hook-events
type:      [review]
area:      [backend]

A Stop hook that ends with exit code 2 sends the model back to work also when its output names a missing file. Before, the words "no such file" anywhere in it, as a failing test suite prints them, counted as a hook that did not find its script, and the turn ended. Now only a single line that says that a script from the hook's own args cannot be opened counts as that, which is what dash, Python and Perl print. docs/HOOKS.md says so. Checked with the tests and Clippy of ocean-hooks, and docs-check.
_________________________________________________________________________________
