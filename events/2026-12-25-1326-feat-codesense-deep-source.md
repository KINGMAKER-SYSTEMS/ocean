time:      [13:26] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/codesense
type:      [bug-report]
area:      [backend]

The outline of a source file could end the daemon. The walk through the syntax tree called itself once for each level, and the parser nests a long union type or a long chain of `+` once per member, so a cut print of a generated file with some 6,000 members overflowed the stack. The walk now keeps its place on the heap. A definition also no longer carries a copy of the names around it or of its own tokens, which would have grown with the square of the depth; ocean-context asks for the tokens of the definitions that it hashes, and the saved hashes stay the same. A new test prints a union of 12,000 members through the built-in bash: it aborts with the old walk and passes now. The council test that failed on macOS was not caused by this branch. The council asks a reviewer again only when at least a millisecond has passed since that reviewer's last vote, and the test's local endpoint answered within the same one. On one Mac it failed in 114 of 200 runs; with an endpoint that takes two milliseconds, in none of 200. Checked with formatting, Clippy and the tests of the touched crates on Linux.
_________________________________________________________________________________
