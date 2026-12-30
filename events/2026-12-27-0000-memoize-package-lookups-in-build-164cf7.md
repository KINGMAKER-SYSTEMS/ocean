time:      [00:00] [12-27-26]
agent:     [claude] [claude-sonnet-5-5]
worktree:  factory/2774-memoize-package-lookups-in-build-164cf7
type:      [refactor]
area:      [ci]

build-scope.py looked for the nearest Cargo.toml once for every matching line, so one run made over 1500 lookups, many for the same folder. The look is now made once for each folder. What a change selects does not change. test-build-scope.py counts the lookups and checks that none is repeated.
_________________________________________________________________________________
